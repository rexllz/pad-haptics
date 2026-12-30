//! A page in the browser for trying every motor of a controller by hand.
//!
//! The server listens on the loopback interface only and wants a key that is part of the
//! address it prints, so other programs and other web pages cannot reach the motors. A motor
//! runs only while the page keeps asking, never longer than a few seconds in one go, and the
//! controller is let go when the page is closed or hidden.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::process::{Command as Process, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use haptic_signal::Takes;

use crate::journal::{Journal, quote};
use crate::rig::{self, Actuator, PLACES, Rig, WAVE_RATE, WaveOut};
use crate::{Args, stopping};

const PAGE: &str = include_str!("ui/index.html");
const STYLE: &str = include_str!("ui/ui.css");
const SCRIPT: &str = include_str!("ui/ui.js");

/// How often the engine looks at what it should be doing.
const TICK: Duration = Duration::from_millis(20);
/// The server leaves when no page has asked for this long.
const IDLE_EXIT: Duration = Duration::from_secs(20 * 60);
/// Largest request head and body that are read.
const MAX_HEAD: usize = 8 * 1024;
const MAX_BODY: usize = 2 * 1024;
/// Connections served at once; more are closed unanswered.
const MAX_CONNECTIONS: usize = 32;
const IO_TIMEOUT: Duration = Duration::from_secs(2);

/// What keeps a motor from running on.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// A hold lasts this long after the page last asked for it.
    pub hold_grace: Duration,
    /// Longest a motor runs without a break.
    pub max_run: Duration,
    /// Longest single pulse.
    pub max_pulse: Duration,
    /// How often to look for a controller while there is none.
    pub reopen_every: Duration,
    /// The controller is let go when no page has asked for this long.
    pub page_alive: Duration,
}

impl Limits {
    pub const REAL: Limits = Limits {
        hold_grace: Duration::from_millis(500),
        max_run: Duration::from_secs(5),
        max_pulse: Duration::from_secs(2),
        reopen_every: Duration::from_secs(1),
        page_alive: Duration::from_secs(3),
    };
}

/// How the count test is paced.
#[derive(Debug, Clone, Copy)]
pub struct Pacing {
    pub on: Duration,
    pub off: Duration,
    /// Silence before the next motor.
    pub pause: Duration,
}

impl Pacing {
    pub const REAL: Pacing = Pacing {
        on: Duration::from_millis(400),
        off: Duration::from_millis(350),
        pause: Duration::from_millis(1500),
    };
}

/// Strength of a count-test pulse for a motor whose slider is at zero.
const COUNT_DEFAULT_PERCENT: u8 = 80;

/// The pitches a page can choose for the tone of a coil, in turns a second. They span what
/// a hand feels well; `PITCH` is where the tone starts out.
pub const PITCHES: [u16; 6] = [40, 60, 80, 120, 180, 250];
const PITCH: u16 = 80;
/// The share of a coil's full swing that a slider at 100 stands for. A steady tone at full
/// swing for seconds is more than any game asks of a coil, and nothing says that every
/// coil takes it gladly.
const TONE_MOST: f32 = 0.8;
/// A tone takes this long to come up to full strength and to die away, so that it neither
/// starts nor ends with a click.
const TONE_FADE: Duration = Duration::from_millis(5);
/// The tone is made this far ahead of the clock, so the coils never run out of it between
/// two looks of the engine.
const TONE_AHEAD: Duration = TICK;
/// Never more than this is made at once, however long the engine was held up.
const TONE_AT_ONCE: Duration = Duration::from_millis(100);
/// The way to the coils is kept open this long after the last tone, so a row of pulses
/// does not open and close it every time.
const WAVE_KEPT: Duration = Duration::from_secs(2);

/// A tone for coils: what a level means to an actuator that takes a waveform.
struct Tone {
    pitch: u16,
    /// Where in its turn the tone is, 0 to 1.
    turn: f32,
    /// How far each coil swings right now, as a share of its full swing.
    swings: Vec<f32>,
    /// Up to when the tone has been made.
    made_until: Option<Instant>,
    /// Since when every coil has been at rest.
    still_since: Option<Instant>,
}

impl Tone {
    fn new() -> Tone {
        Tone { pitch: PITCH, turn: 0.0, swings: Vec::new(), made_until: None, still_since: None }
    }

    fn moves(&self) -> bool {
        self.swings.iter().any(|swing| *swing > 0.0)
    }

    /// The next `instants` of the tone, one sample for every coil at every instant. Each
    /// coil goes towards its share in `wanted` a little at every instant.
    fn make(&mut self, wanted: &[f32], instants: usize) -> Vec<f32> {
        self.swings.resize(wanted.len(), 0.0);
        let step = 1.0 / (TONE_FADE.as_secs_f32() * WAVE_RATE as f32);
        let mut samples = Vec::with_capacity(instants * wanted.len());
        for _ in 0..instants {
            let value = (std::f32::consts::TAU * self.turn).sin();
            for (swing, wanted) in self.swings.iter_mut().zip(wanted) {
                *swing += (wanted - *swing).clamp(-step, step);
                samples.push(value * *swing);
            }
            self.turn = (self.turn + f32::from(self.pitch) / WAVE_RATE as f32).fract();
        }
        samples
    }
}

/// What a page can ask for. `seq` orders the requests of a page: one that arrives after a
/// newer one was handled is dropped, so a late "hold" cannot undo a "stop".
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Command {
    /// A page asked for the state.
    Seen,
    /// Run at these levels for as long as the page keeps asking.
    Hold {
        seq: u64,
        levels: Vec<u8>,
    },
    /// Run at these levels for a fixed time.
    Pulse {
        seq: u64,
        levels: Vec<u8>,
        length: Duration,
    },
    /// One motor after another; the number of pulses says which one it is.
    Count {
        seq: u64,
        levels: Vec<u8>,
    },
    Stop {
        seq: u64,
    },
    /// The pitch of the tone that coils are given, one of [`PITCHES`].
    Pitch {
        hz: u16,
    },
    /// Where the person felt an actuator: place ids joined by commas, "nothing" or "unset".
    Felt {
        actuator: String,
        places: String,
    },
}

#[derive(Debug, Clone)]
struct Step {
    levels: Vec<u8>,
    length: Duration,
    label: String,
}

#[derive(Debug, Clone)]
enum Doing {
    Idle,
    Hold { levels: Vec<u8>, until: Instant },
    Plan { name: &'static str, steps: Vec<Step>, started: Instant },
}

/// The steps of a count test over the first group of `actuators`.
fn count_plan(actuators: &[Actuator], levels: &[u8], pacing: Pacing) -> Vec<Step> {
    let Some(group) = actuators.first().map(|a| a.group) else {
        return Vec::new();
    };
    let zeros = vec![0u8; actuators.len()];
    let mut steps = Vec::new();
    for (nth, (index, actuator)) in actuators.iter().enumerate().filter(|(_, a)| a.group == group).enumerate()
    {
        let pulses = nth + 1;
        let mut on = zeros.clone();
        on[index] = match levels.get(index) {
            Some(level) if *level > 0 => (*level).min(100),
            _ => COUNT_DEFAULT_PERCENT,
        };
        for pulse in 1..=pulses {
            let label = format!("{}: pulse {pulse} of {pulses}", actuator.label);
            steps.push(Step { levels: on.clone(), length: pacing.on, label: label.clone() });
            steps.push(Step { levels: zeros.clone(), length: pacing.off, label });
        }
        steps.push(Step { levels: zeros.clone(), length: pacing.pause, label: "pause".to_string() });
    }
    steps
}

fn describe(actuators: &[Actuator], levels: &[u8]) -> String {
    let on: Vec<String> = actuators
        .iter()
        .zip(levels)
        .filter(|(_, level)| **level > 0)
        .map(|(a, level)| format!("{} {level}", a.id))
        .collect();
    if on.is_empty() { "all off".to_string() } else { on.join(", ") }
}

type Opener = Box<dyn FnMut(&Journal) -> Result<Box<dyn Rig>, String>>;

/// Decides, from what pages asked for and from the clock, what the motors do right now.
pub struct Engine {
    open: Opener,
    journal: Journal,
    limits: Limits,
    pacing: Pacing,
    rig: Option<Box<dyn Rig>>,
    actuators: Vec<Actuator>,
    doing: Doing,
    step: String,
    applied: Vec<u8>,
    running_since: Option<Instant>,
    /// A hold ran into the limit; holds are ignored until the page lets go.
    tripped: bool,
    last_hold: Option<Instant>,
    last_seen: Option<Instant>,
    last_open_try: Option<Instant>,
    last_seq: u64,
    hint: String,
    message: String,
    felt: Vec<(String, String)>,
    /// The way to the coils of the controller, while it is open.
    wave: Option<Box<dyn WaveOut>>,
    tone: Tone,
}

impl Engine {
    pub fn new(open: Opener, journal: Journal, limits: Limits, pacing: Pacing) -> Engine {
        Engine {
            open,
            journal,
            limits,
            pacing,
            rig: None,
            actuators: Vec::new(),
            doing: Doing::Idle,
            step: String::new(),
            applied: Vec::new(),
            running_since: None,
            tripped: false,
            last_hold: None,
            last_seen: None,
            last_open_try: None,
            last_seq: 0,
            hint: "Looking for a controller.".to_string(),
            message: String::new(),
            felt: Vec::new(),
            wave: None,
            tone: Tone::new(),
        }
    }

    /// Whether `seq` is the newest request so far.
    fn fresh(&mut self, seq: u64) -> bool {
        if seq < self.last_seq {
            return false;
        }
        self.last_seq = seq;
        true
    }

    /// Levels that fit the controller, or `None` with a message for the page.
    fn checked(&mut self, levels: Vec<u8>) -> Option<Vec<u8>> {
        if self.rig.is_none() {
            self.message = "No controller is connected.".to_string();
            return None;
        }
        if levels.len() != self.actuators.len() {
            self.message = "That request does not fit this controller; reload the page.".to_string();
            return None;
        }
        Some(levels.into_iter().map(|level| level.min(100)).collect())
    }

    pub fn handle(&mut self, command: Command, now: Instant) {
        self.last_seen = Some(now);
        match command {
            Command::Seen => {}
            Command::Stop { seq } => {
                if self.fresh(seq) {
                    self.doing = Doing::Idle;
                }
            }
            Command::Pitch { hz } => {
                if PITCHES.contains(&hz) {
                    self.tone.pitch = hz;
                    self.journal.note("pitch", &hz.to_string());
                } else {
                    self.message = "That pitch is not one of those on offer.".to_string();
                }
            }
            Command::Hold { seq, levels } => {
                if !self.fresh(seq) {
                    return;
                }
                self.last_hold = Some(now);
                if self.tripped {
                    return;
                }
                if let Some(levels) = self.checked(levels) {
                    self.doing = Doing::Hold { levels, until: now + self.limits.hold_grace };
                    self.message.clear();
                }
            }
            Command::Pulse { seq, levels, length } => {
                if !self.fresh(seq) {
                    return;
                }
                if let Some(levels) = self.checked(levels) {
                    let length = length.min(self.limits.max_pulse);
                    let label = describe(&self.actuators, &levels);
                    self.doing = Doing::Plan {
                        name: "pulse",
                        steps: vec![Step { levels, length, label }],
                        started: now,
                    };
                    self.message.clear();
                }
            }
            Command::Count { seq, levels } => {
                if !self.fresh(seq) {
                    return;
                }
                if let Some(levels) = self.checked(levels) {
                    let steps = count_plan(&self.actuators, &levels, self.pacing);
                    self.doing = Doing::Plan { name: "count", steps, started: now };
                    self.message.clear();
                }
            }
            Command::Felt { actuator, places } => {
                let known = self.actuators.iter().any(|a| a.id == actuator);
                let valid = places == "unset"
                    || places.split(',').all(|p| p == "nothing" || PLACES.iter().any(|(id, _)| *id == p));
                if !known || !valid {
                    self.message = "That answer names something this controller does not have.".to_string();
                    return;
                }
                self.felt.retain(|(a, _)| *a != actuator);
                if places != "unset" {
                    self.felt.push((actuator.clone(), places.clone()));
                }
                self.journal.note("felt", &format!("{actuator}: {places}"));
            }
        }
    }

    /// The levels wanted at `now` and what to call them. Ends whatever has run its course.
    fn target(&mut self, now: Instant) -> (Vec<u8>, String) {
        let found = match &self.doing {
            Doing::Idle => None,
            Doing::Hold { levels, until } => (now < *until).then(|| (levels.clone(), "holding".to_string())),
            Doing::Plan { steps, started, .. } => {
                let mut at = now.saturating_duration_since(*started);
                let mut found = None;
                for step in steps {
                    if at < step.length {
                        found = Some((step.levels.clone(), step.label.clone()));
                        break;
                    }
                    at -= step.length;
                }
                found
            }
        };
        found.unwrap_or_else(|| {
            if matches!(self.doing, Doing::Hold { .. }) {
                self.message = "Released: the page stopped asking.".to_string();
            }
            self.doing = Doing::Idle;
            (vec![0; self.actuators.len()], String::new())
        })
    }

    /// Bring the motors in line with what is wanted at `now`.
    pub fn step(&mut self, now: Instant) {
        let since = |at: Instant| now.saturating_duration_since(at);
        if self.tripped && self.last_hold.is_none_or(|at| since(at) >= self.limits.hold_grace) {
            self.tripped = false;
        }
        if self.last_seen.is_none_or(|at| since(at) >= self.limits.page_alive) {
            if self.rig.is_some() {
                self.let_go("No page is asking any more, so the controller was let go.");
            }
            return;
        }
        if self.rig.is_none() && self.last_open_try.is_none_or(|at| since(at) >= self.limits.reopen_every) {
            self.last_open_try = Some(now);
            match (self.open)(&self.journal) {
                Ok(rig) => {
                    self.actuators = rig.actuators();
                    self.applied = vec![0; self.actuators.len()];
                    self.hint.clear();
                    self.journal.note("rig", &rig.title());
                    self.rig = Some(rig);
                }
                Err(problem) => self.hint = problem,
            }
        }
        if self.rig.is_none() {
            self.doing = Doing::Idle;
            return;
        }

        let (mut target, mut step) = self.target(now);
        if target.iter().any(|level| *level > 0) {
            let started = *self.running_since.get_or_insert(now);
            if since(started) >= self.limits.max_run {
                self.tripped = matches!(self.doing, Doing::Hold { .. });
                self.doing = Doing::Idle;
                self.running_since = None;
                self.message = format!(
                    "Stopped after {} s, the longest a motor runs in one go.",
                    self.limits.max_run.as_secs_f32()
                );
                target = vec![0; self.actuators.len()];
                step.clear();
            }
        } else {
            self.running_since = None;
        }
        self.step = step;

        if target != self.applied {
            self.journal.note("apply", &describe(&self.actuators, &target));
            let result = match &mut self.rig {
                // While the way to the coils is open, a stop would close it under the tone
                // that is still dying away. The coils are stopped a moment later.
                Some(rig) if target.iter().all(|level| *level == 0) && self.wave.is_none() => {
                    rig.stop();
                    Ok(())
                }
                Some(rig) => rig.apply(&target),
                None => Ok(()),
            };
            match result {
                Ok(()) => self.applied = target,
                Err(problem) => self.let_go(&format!("The controller was lost: {problem}")),
            }
        }
        self.sound_the_coils(now);
    }

    /// Give every coil the tone its level asks for at `now`.
    fn sound_the_coils(&mut self, now: Instant) {
        let coils: Vec<usize> = (0..self.actuators.len())
            .filter(|&index| self.actuators[index].takes == Takes::Waveform)
            .collect();
        let Some(rig) = self.rig.as_mut() else {
            return;
        };
        if coils.is_empty() {
            return;
        }
        let wanted: Vec<f32> = coils
            .iter()
            .map(|&index| {
                f32::from(self.applied.get(index).copied().unwrap_or(0).min(100)) / 100.0 * TONE_MOST
            })
            .collect();
        if wanted.iter().all(|share| *share == 0.0) && !self.tone.moves() {
            // Nothing sounds and nothing is asked for.
            self.tone.made_until = None;
            let since = *self.tone.still_since.get_or_insert(now);
            if self.wave.is_some() && now.saturating_duration_since(since) >= WAVE_KEPT {
                self.wave = None;
                rig.stop();
                self.journal.note("coils", "closed");
            }
            return;
        }
        self.tone.still_since = None;
        if self.wave.is_none() {
            match rig.wave() {
                Ok(Some(wave)) => {
                    self.wave = Some(wave);
                    self.journal.note("coils", &format!("open, a tone of {} Hz", self.tone.pitch));
                }
                Ok(None) => return,
                Err(problem) => {
                    self.message = format!("The coils cannot be reached: {problem}");
                    self.doing = Doing::Idle;
                    return;
                }
            }
        }
        let from = self.tone.made_until.unwrap_or(now);
        let until = now + TONE_AHEAD;
        let length = until.saturating_duration_since(from).min(TONE_AT_ONCE);
        let instants = (length.as_secs_f64() * f64::from(WAVE_RATE)).round() as usize;
        self.tone.made_until = Some(until);
        if instants == 0 {
            return;
        }
        let samples = self.tone.make(&wanted, instants);
        if let Some(wave) = self.wave.as_mut() {
            wave.write(&samples);
        }
    }

    /// Spend `budget` listening to the controller, or asleep when there is none.
    pub fn poll(&mut self, budget: Duration) {
        match &mut self.rig {
            Some(rig) => {
                if let Err(problem) = rig.poll(budget) {
                    self.let_go(&format!("The controller was lost: {problem}"));
                }
            }
            None => thread::sleep(budget),
        }
    }

    /// Switch everything off and close the controller.
    fn let_go(&mut self, why: &str) {
        self.wave = None;
        self.tone = Tone { pitch: self.tone.pitch, ..Tone::new() };
        if let Some(mut rig) = self.rig.take() {
            rig.stop();
            self.journal.note("let-go", why);
        }
        self.doing = Doing::Idle;
        self.step.clear();
        self.applied.clear();
        self.running_since = None;
        self.hint = why.to_string();
    }

    pub fn shut_down(&mut self) {
        self.let_go("The motor test has ended.");
    }

    /// Whether no page has asked for a long time.
    pub fn idle(&self, now: Instant, started: Instant) -> bool {
        now.saturating_duration_since(self.last_seen.unwrap_or(started)) >= IDLE_EXIT
    }

    pub fn felt(&self) -> &[(String, String)] {
        &self.felt
    }

    /// Everything a page shows, as JSON.
    pub fn view(&self) -> String {
        let list = |items: Vec<String>| format!("[{}]", items.join(","));
        let rig = match &self.rig {
            Some(rig) => {
                let actuators = self
                    .actuators
                    .iter()
                    .map(|a| {
                        format!(
                            "{{\"id\":{},\"label\":{},\"place\":{},\"group\":{},\"coil\":{}}}",
                            quote(a.id),
                            quote(a.label),
                            quote(a.place),
                            quote(a.group),
                            a.takes == Takes::Waveform
                        )
                    })
                    .collect();
                let facts = rig
                    .facts()
                    .iter()
                    .map(|(name, value)| format!("[{},{}]", quote(name), quote(value)))
                    .collect();
                let sensors = match rig.sensors() {
                    Some(s) => format!(
                        "{{\"axes\":{},\"buttons\":{}}}",
                        list(
                            s.axes.iter().map(|(name, value)| format!("[{},{value}]", quote(name))).collect()
                        ),
                        list(s.buttons.iter().map(|b| quote(b)).collect())
                    ),
                    None => "null".to_string(),
                };
                format!(
                    "{{\"title\":{},\"actuators\":{},\"facts\":{},\"sensors\":{sensors}}}",
                    quote(&rig.title()),
                    list(actuators),
                    list(facts)
                )
            }
            None => "null".to_string(),
        };
        let doing = match &self.doing {
            Doing::Idle => "idle",
            Doing::Hold { .. } => "hold",
            Doing::Plan { name, .. } => name,
        };
        let felt: Vec<String> =
            self.felt.iter().map(|(a, places)| format!("{}:{}", quote(a), quote(places))).collect();
        let places = PLACES.iter().map(|(id, label)| format!("[{},{}]", quote(id), quote(label))).collect();
        format!(
            "{{\"rig\":{rig},\"hint\":{},\"levels\":{},\"doing\":{},\"step\":{},\"message\":{},\
             \"tripped\":{},\"felt\":{{{}}},\"places\":{},\"max_run_ms\":{},\"journal\":{},\
             \"pitch\":{},\"pitches\":{}}}",
            quote(&self.hint),
            list(self.applied.iter().map(u8::to_string).collect()),
            quote(doing),
            quote(&self.step),
            quote(&self.message),
            self.tripped,
            felt.join(","),
            list(places),
            self.limits.max_run.as_millis(),
            quote(&self.journal.path().map(|p| p.display().to_string()).unwrap_or_default()),
            self.tone.pitch,
            list(PITCHES.iter().map(u16::to_string).collect()),
        )
    }
}

/// One request, as far as this server cares.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Request {
    method: String,
    path: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    body: String,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(n, _)| n == name).map(|(_, v)| v.as_str())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Reply {
    status: u16,
    kind: &'static str,
    body: String,
}

impl Reply {
    fn text(status: u16, body: &str) -> Reply {
        Reply { status, kind: "text/plain; charset=utf-8", body: body.to_string() }
    }
}

/// What the request handlers share with the engine.
struct Site {
    port: u16,
    key: String,
    view: Mutex<String>,
    commands: Mutex<Sender<Command>>,
}

impl Site {
    fn send(&self, command: Command) {
        // The engine is gone only while the process is leaving.
        let _ = self.commands.lock().unwrap_or_else(|p| p.into_inner()).send(command);
    }

    fn view(&self) -> String {
        self.view.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// The two names this server answers to. A request that reached it under another name
    /// came through a DNS trick.
    fn is_own_name(&self, host: &str) -> bool {
        host == format!("127.0.0.1:{}", self.port) || host == format!("localhost:{}", self.port)
    }

    fn is_own_origin(&self, origin: &str) -> bool {
        origin.strip_prefix("http://").is_some_and(|host| self.is_own_name(host))
    }
}

/// Compare without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn parse_command(body: &str) -> Result<Command, &'static str> {
    let field = |name: &str| body.split('&').find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='));
    let seq = || field("n").and_then(|n| n.parse::<u64>().ok()).ok_or("n must be a number");
    let levels = || -> Result<Vec<u8>, &'static str> {
        let text = field("l").ok_or("l is missing")?;
        text.split(',').map(|n| n.parse::<u8>().map_err(|_| "l must be numbers from 0 to 100")).collect()
    };
    let name = |text: &str| {
        !text.is_empty()
            && text.len() <= 80
            && text.bytes().all(|b| b.is_ascii_lowercase() || b == b'-' || b == b',')
    };
    match field("op") {
        Some("stop") => Ok(Command::Stop { seq: seq()? }),
        Some("hold") => Ok(Command::Hold { seq: seq()?, levels: levels()? }),
        Some("pulse") => {
            let ms = field("ms").and_then(|ms| ms.parse::<u64>().ok()).ok_or("ms must be a number")?;
            Ok(Command::Pulse { seq: seq()?, levels: levels()?, length: Duration::from_millis(ms) })
        }
        Some("count") => Ok(Command::Count { seq: seq()?, levels: levels()? }),
        Some("pitch") => {
            let hz = field("hz").and_then(|hz| hz.parse::<u16>().ok()).ok_or("hz must be a number")?;
            Ok(Command::Pitch { hz })
        }
        Some("felt") => match (field("a"), field("v")) {
            (Some(actuator), Some(places)) if name(actuator) && name(places) => {
                Ok(Command::Felt { actuator: actuator.to_string(), places: places.to_string() })
            }
            _ => Err("a and v must be lower-case names"),
        },
        _ => Err("unknown op"),
    }
}

fn route(request: &Request, site: &Site) -> Reply {
    if !request.header("host").is_some_and(|host| site.is_own_name(host)) {
        return Reply::text(421, "this server answers only to its own address");
    }
    let keyed = || request.header("x-pad-haptics-key").is_some_and(|key| same(key, &site.key));
    match (request.method.as_str(), request.path.as_str()) {
        ("GET", "/") => Reply { status: 200, kind: "text/html; charset=utf-8", body: PAGE.to_string() },
        ("GET", "/ui.css") => Reply { status: 200, kind: "text/css; charset=utf-8", body: STYLE.to_string() },
        ("GET", "/ui.js") => {
            Reply { status: 200, kind: "text/javascript; charset=utf-8", body: SCRIPT.to_string() }
        }
        ("GET", "/state") if keyed() => {
            site.send(Command::Seen);
            Reply { status: 200, kind: "application/json", body: site.view() }
        }
        ("POST", "/do") if keyed() => {
            if request.header("origin").is_some_and(|origin| !site.is_own_origin(origin)) {
                return Reply::text(403, "requests from other pages are refused");
            }
            match parse_command(&request.body) {
                Ok(command) => {
                    site.send(command);
                    Reply { status: 200, kind: "application/json", body: site.view() }
                }
                Err(problem) => Reply::text(400, problem),
            }
        }
        ("GET", "/state") | ("POST", "/do") => Reply::text(403, "the key is missing or wrong"),
        (_, "/" | "/ui.css" | "/ui.js" | "/state" | "/do") => Reply::text(405, "method not allowed"),
        _ => Reply::text(404, "not found"),
    }
}

/// Read one request. The error is the status to answer with.
fn read_request(stream: &mut impl Read) -> Result<Request, u16> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 1024];
    let head_end = loop {
        if let Some(at) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break at;
        }
        if data.len() > MAX_HEAD {
            return Err(431);
        }
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => data.extend_from_slice(&chunk[..n]),
        }
    };
    let head = std::str::from_utf8(&data[..head_end]).map_err(|_| 400u16)?;
    let mut lines = head.split("\r\n");
    let mut first = lines.next().unwrap_or("").split(' ');
    let (Some(method), Some(target), Some(version), None) =
        (first.next(), first.next(), first.next(), first.next())
    else {
        return Err(400);
    };
    if !version.starts_with("HTTP/1.") {
        return Err(400);
    }
    let headers: Vec<(String, String)> = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(name, value)| (name.trim().to_ascii_lowercase(), value.trim().to_string()))
        .collect();
    let length = match headers.iter().find(|(name, _)| name == "content-length") {
        Some((_, value)) => value.parse::<usize>().map_err(|_| 400u16)?,
        None => 0,
    };
    if length > MAX_BODY {
        return Err(413);
    }
    let mut body = data[head_end + 4..].to_vec();
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => return Err(400),
            Ok(n) => body.extend_from_slice(&chunk[..n]),
        }
    }
    body.truncate(length);
    Ok(Request {
        method: method.to_string(),
        path: target.split('?').next().unwrap_or("").to_string(),
        headers,
        body: String::from_utf8(body).map_err(|_| 400u16)?,
    })
}

fn status_text(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        413 => "Content Too Large",
        421 => "Misdirected Request",
        431 => "Request Header Fields Too Large",
        _ => "Error",
    }
}

/// The reply as bytes. Nothing may be loaded from elsewhere, nothing may embed the page, and
/// the browser is told not to keep a copy.
fn encode(reply: &Reply) -> Vec<u8> {
    let head = format!(
        "HTTP/1.1 {} {}\r\n\
         Content-Type: {}\r\n\
         Content-Length: {}\r\n\
         Cache-Control: no-store\r\n\
         X-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\n\
         Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
         connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\
         Connection: close\r\n\r\n",
        reply.status,
        status_text(reply.status),
        reply.kind,
        reply.body.len()
    );
    let mut bytes = head.into_bytes();
    bytes.extend_from_slice(reply.body.as_bytes());
    bytes
}

fn answer(mut stream: TcpStream, site: &Site) {
    let _ = stream.set_read_timeout(Some(IO_TIMEOUT));
    let _ = stream.set_write_timeout(Some(IO_TIMEOUT));
    let reply = match read_request(&mut stream) {
        Ok(request) => route(&request, site),
        Err(status) => Reply::text(status, status_text(status)),
    };
    let _ = stream.write_all(&encode(&reply));
}

/// Counts one connection for as long as it lives.
struct Busy(Arc<AtomicUsize>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

fn serve(listener: TcpListener, site: Arc<Site>) {
    let count = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(stream) = stream else { continue };
        if count.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            count.fetch_sub(1, Ordering::SeqCst);
            continue;
        }
        let busy = Busy(count.clone());
        let site = site.clone();
        // If the thread cannot be started, dropping the closure closes the connection.
        let _ = thread::Builder::new().name("ui-http".into()).spawn(move || {
            let _busy = busy;
            answer(stream, &site);
        });
    }
}

/// A key nobody can guess: 128 bits from the kernel, as hex.
fn fresh_key() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut source| source.read_exact(&mut bytes))
        .map_err(|e| format!("cannot read /dev/urandom: {e}"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

/// `pad-haptics ui`
pub fn run(mut args: Args) -> Result<(), String> {
    let port: u16 = args.number("--port")?.unwrap_or(0);
    let wanted = args.text("--pad")?;
    let no_open = args.flag("--no-open");
    args.finish()?;

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))
        .map_err(|e| format!("cannot listen on 127.0.0.1:{port}: {e}"))?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let key = fresh_key()?;
    let (sender, receiver) = mpsc::channel();
    let site = Arc::new(Site {
        port,
        key: key.clone(),
        view: Mutex::new("{}".to_string()),
        commands: Mutex::new(sender),
    });
    let for_server = site.clone();
    thread::Builder::new()
        .name("ui-listen".into())
        .spawn(move || serve(listener, for_server))
        .map_err(|e| format!("cannot start the server thread: {e}"))?;

    let journal = Journal::create("ui");
    let url = format!("http://127.0.0.1:{port}/#k={key}");
    println!("motor test page: {url}");
    println!("only this address works, and only from this computer");
    if let Some(path) = journal.path() {
        println!("journal: {}", path.display());
    }
    println!("Ctrl+C ends it; so do {} minutes without a page", IDLE_EXIT.as_secs() / 60);
    if !no_open {
        // The desktop's own way to open an address; without it the address above still works.
        if let Ok(mut child) = Process::new("xdg-open")
            .arg(&url)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            thread::spawn(move || {
                let _ = child.wait();
            });
        }
    }

    let open: Opener = Box::new(move |journal| rig::open(journal, wanted.as_deref()));
    let mut engine = Engine::new(open, journal, Limits::REAL, Pacing::REAL);
    let started = Instant::now();
    while !stopping() {
        let now = Instant::now();
        while let Ok(command) = receiver.try_recv() {
            engine.handle(command, now);
        }
        engine.step(now);
        *site.view.lock().unwrap_or_else(|p| p.into_inner()) = engine.view();
        if engine.idle(now, started) {
            println!("no page has asked for {} minutes; leaving", IDLE_EXIT.as_secs() / 60);
            break;
        }
        engine.poll(TICK);
    }
    engine.shut_down();
    if !engine.felt().is_empty() {
        println!("what was felt:");
        for (actuator, places) in engine.felt() {
            println!("  {actuator}: {places}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::rc::Rc;

    const GROUP_A: &str = "first";
    const GROUP_B: &str = "second";

    fn three_actuators() -> Vec<Actuator> {
        vec![
            Actuator {
                id: "one",
                label: "One",
                place: "left-grip",
                group: GROUP_A,
                carries: &[],
                takes: Takes::Strength,
            },
            Actuator {
                id: "two",
                label: "Two",
                place: "right-grip",
                group: GROUP_A,
                carries: &[],
                takes: Takes::Strength,
            },
            Actuator {
                id: "other",
                label: "Other",
                place: "left-trigger",
                group: GROUP_B,
                carries: &[],
                takes: Takes::Strength,
            },
        ]
    }

    /// What happened to the fake controller, in order.
    type Log = Rc<RefCell<Vec<String>>>;
    /// Every sample its coils were given.
    type Waves = Arc<Mutex<Vec<f32>>>;

    /// How the coils of a fake controller are.
    #[derive(Clone, Copy, PartialEq)]
    enum Coils {
        None,
        /// The first two actuators take a waveform.
        Two,
        /// As `Two`, but the way to them cannot be opened.
        OutOfReach,
    }

    struct FakeRig {
        log: Log,
        fail_apply: Rc<RefCell<bool>>,
        fail_poll: Rc<RefCell<bool>>,
        coils: Coils,
        waves: Waves,
    }

    struct FakeWave(Waves);
    impl WaveOut for FakeWave {
        fn write(&mut self, samples: &[f32]) {
            self.0.lock().unwrap().extend_from_slice(samples);
        }
    }

    impl Rig for FakeRig {
        fn title(&self) -> String {
            "fake \"pad\" <b>".to_string()
        }

        fn actuators(&self) -> Vec<Actuator> {
            let mut all = three_actuators();
            if self.coils != Coils::None {
                all[0].takes = Takes::Waveform;
                all[1].takes = Takes::Waveform;
            }
            all
        }

        fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
            match self.coils {
                Coils::None => Ok(None),
                Coils::Two => {
                    self.log.borrow_mut().push("wave".to_string());
                    Ok(Some(Box::new(FakeWave(Arc::clone(&self.waves)))))
                }
                Coils::OutOfReach => Err("no sound card".to_string()),
            }
        }

        fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
            if *self.fail_apply.borrow() {
                return Err("unplugged".to_string());
            }
            self.log.borrow_mut().push(format!("apply {levels:?}"));
            Ok(())
        }

        fn renew(&mut self) -> Result<(), String> {
            self.log.borrow_mut().push("renew".to_string());
            Ok(())
        }

        fn stop(&mut self) {
            self.log.borrow_mut().push("stop".to_string());
        }

        fn poll(&mut self, _budget: Duration) -> Result<(), String> {
            if *self.fail_poll.borrow() { Err("gone".to_string()) } else { Ok(()) }
        }

        fn facts(&self) -> Vec<(String, String)> {
            vec![("Battery".to_string(), "50 %\n".to_string())]
        }

        fn sensors(&self) -> Option<rig::Sensors> {
            Some(rig::Sensors { axes: vec![("LX", 128), ("LT", 0)], buttons: vec!["A"] })
        }
    }

    impl Drop for FakeRig {
        fn drop(&mut self) {
            self.log.borrow_mut().push("closed".to_string());
        }
    }

    struct Bench {
        engine: Engine,
        log: Log,
        fail_apply: Rc<RefCell<bool>>,
        fail_poll: Rc<RefCell<bool>>,
        present: Rc<RefCell<bool>>,
        waves: Waves,
        start: Instant,
        seq: u64,
    }

    const QUICK: Pacing = Pacing {
        on: Duration::from_millis(400),
        off: Duration::from_millis(350),
        pause: Duration::from_millis(1500),
    };

    impl Bench {
        fn new() -> Bench {
            Bench::with(Coils::None)
        }

        fn with(coils: Coils) -> Bench {
            let log: Log = Rc::default();
            let fail_apply = Rc::new(RefCell::new(false));
            let fail_poll = Rc::new(RefCell::new(false));
            let present = Rc::new(RefCell::new(true));
            let waves = Waves::default();
            let (l, fa, fp, p, w) =
                (log.clone(), fail_apply.clone(), fail_poll.clone(), present.clone(), waves.clone());
            let open: Opener = Box::new(move |_journal| {
                l.borrow_mut().push("open".to_string());
                if *p.borrow() {
                    Ok(Box::new(FakeRig {
                        log: l.clone(),
                        fail_apply: fa.clone(),
                        fail_poll: fp.clone(),
                        coils,
                        waves: w.clone(),
                    }) as Box<dyn Rig>)
                } else {
                    Err("nothing connected".to_string())
                }
            });
            let engine = Engine::new(open, Journal::off(), Limits::REAL, QUICK);
            Bench { engine, log, fail_apply, fail_poll, present, waves, start: Instant::now(), seq: 0 }
        }

        /// Hold `levels` from `from` to `to`, a look every 20 ms as the real engine does.
        fn hold_through(&mut self, from: u64, to: u64, levels: &[u8]) {
            for ms in (from..to).step_by(20) {
                self.hold(ms, levels);
            }
        }

        /// Let `from` to `to` pass with a page watching and nothing asked for.
        fn watch_through(&mut self, from: u64, to: u64) {
            for ms in (from..to).step_by(20) {
                self.watch(ms);
            }
        }

        /// What one of the two coils was given so far.
        fn coil(&self, which: usize) -> Vec<f32> {
            self.waves.lock().unwrap().chunks(2).map(|instant| instant[which]).collect()
        }

        fn at(&self, ms: u64) -> Instant {
            self.start + Duration::from_millis(ms)
        }

        fn next_seq(&mut self) -> u64 {
            self.seq += 1;
            self.seq
        }

        /// A page asks for the state, and the engine takes a step.
        fn watch(&mut self, ms: u64) {
            self.engine.handle(Command::Seen, self.at(ms));
            self.engine.step(self.at(ms));
        }

        fn hold(&mut self, ms: u64, levels: &[u8]) {
            let seq = self.next_seq();
            self.engine.handle(Command::Hold { seq, levels: levels.to_vec() }, self.at(ms));
            self.engine.step(self.at(ms));
        }

        fn stop(&mut self, ms: u64) {
            let seq = self.next_seq();
            self.engine.handle(Command::Stop { seq }, self.at(ms));
            self.engine.step(self.at(ms));
        }

        fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }

        fn take_log(&self) -> Vec<String> {
            std::mem::take(&mut *self.log.borrow_mut())
        }
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    /// How often a waveform comes up through zero in a second, and how far off that count
    /// can be: by one turn more or less at the ends.
    fn turns_a_second(samples: &[f32]) -> (f32, f32) {
        let ups = samples.windows(2).filter(|pair| pair[0] <= 0.0 && pair[1] > 0.0).count();
        let seconds = samples.len() as f32 / WAVE_RATE as f32;
        (ups as f32 / seconds, 1.0 / seconds)
    }

    #[test]
    fn a_coil_is_given_a_tone_as_strong_as_its_slider_and_the_other_coil_rests() {
        let mut bench = Bench::with(Coils::Two);
        bench.watch(0);
        bench.hold_through(0, 400, &[50, 0, 60]);
        let (one, two) = (bench.coil(0), bench.coil(1));
        // As much as the time that passed, the last look having made the tone up to 400 ms.
        assert_eq!(one.len(), 400 * WAVE_RATE as usize / 1_000);
        assert!((peak(&one) - 0.5 * TONE_MOST).abs() < 0.005, "peak {}", peak(&one));
        assert_eq!(peak(&two), 0.0);
        let (pitch, off) = turns_a_second(&one[2_400..]);
        assert!((pitch - 80.0).abs() <= off, "{pitch} Hz");
        // It comes up without a click: no jump from one instant to the next.
        let jump = one.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max);
        assert!(jump < 0.01, "a jump of {jump}");
        assert_eq!(one[0], 0.0);
        // The way to the coils was opened once, and the motor beside them ran as before.
        assert_eq!(bench.log().iter().filter(|line| *line == "wave").count(), 1);
        assert!(bench.log().contains(&"apply [50, 0, 60]".to_string()));
    }

    #[test]
    fn a_tone_dies_away_when_let_go_and_the_coils_are_closed_a_moment_later() {
        let mut bench = Bench::with(Coils::Two);
        bench.watch(0);
        bench.hold_through(0, 200, &[100, 100, 0]);
        let at_stop = bench.coil(0).len();
        bench.stop(200);
        // Everything is off without the way to the coils being closed under the tone.
        assert_eq!(bench.log().last().map(String::as_str), Some("apply [0, 0, 0]"));
        bench.watch_through(220, 400);
        let one = bench.coil(0);
        let fade = WAVE_RATE as usize * 5 / 1_000;
        assert_eq!(one.len(), at_stop + 960, "one more look's worth, and then no more");
        assert!(peak(&one[at_stop..at_stop + fade / 2]) > 0.1, "it dies away, it is not cut");
        let jump = one.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max);
        assert!(jump < 0.02, "a jump of {jump}");
        assert_eq!(peak(&one[at_stop + fade + 1..]), 0.0);
        assert!(!bench.log().contains(&"stop".to_string()), "still open for the next pulse");

        // A moment later the coils are closed and the controller is stopped as a whole.
        bench.watch_through(400, 2_400);
        assert_eq!(bench.log().last().map(String::as_str), Some("stop"));
        assert_eq!(bench.coil(0).len(), one.len());
        // The next tone opens them again.
        bench.hold_through(2_400, 2_500, &[0, 30, 0]);
        assert_eq!(bench.log().iter().filter(|line| *line == "wave").count(), 2);
        assert!((peak(&bench.coil(1)[one.len()..]) - 0.3 * TONE_MOST).abs() < 0.005);
    }

    #[test]
    fn the_pitch_is_one_of_those_on_offer() {
        let mut bench = Bench::with(Coils::Two);
        bench.watch(0);
        bench.engine.handle(Command::Pitch { hz: 180 }, bench.at(0));
        assert!(bench.engine.view().contains("\"pitch\":180,\"pitches\":[40,60,80,120,180,250]"));
        bench.hold_through(0, 300, &[80, 0, 0]);
        let (pitch, off) = turns_a_second(&bench.coil(0)[2_400..]);
        assert!((pitch - 180.0).abs() <= off, "{pitch} Hz");

        bench.engine.handle(Command::Pitch { hz: 5_000 }, bench.at(300));
        assert!(bench.engine.view().contains("\"pitch\":180,"), "another pitch is refused");
        assert!(bench.engine.view().contains("not one of those on offer"));
    }

    #[test]
    fn coils_that_cannot_be_reached_are_said_so() {
        let mut bench = Bench::with(Coils::OutOfReach);
        bench.watch(0);
        bench.hold(0, &[80, 0, 0]);
        assert!(bench.engine.view().contains("The coils cannot be reached: no sound card"));
        assert!(bench.waves.lock().unwrap().is_empty());
        assert!(bench.engine.view().contains("\"doing\":\"idle\""));
    }

    #[test]
    fn a_controller_without_coils_is_never_asked_for_a_way_to_them() {
        let mut bench = Bench::new();
        bench.watch(0);
        bench.hold_through(0, 200, &[80, 80, 80]);
        bench.stop(200);
        assert!(!bench.log().contains(&"wave".to_string()));
        assert_eq!(bench.log().last().map(String::as_str), Some("stop"), "and it is stopped at once");
        assert!(bench.engine.view().contains("\"coil\":false"));
    }

    #[test]
    fn never_more_than_a_tenth_of_a_second_of_tone_is_made_at_once() {
        let mut bench = Bench::with(Coils::Two);
        bench.watch(0);
        bench.hold(0, &[80, 0, 0]);
        let before = bench.coil(0).len();
        // The engine is held up for longer than that.
        bench.hold(400, &[80, 0, 0]);
        assert_eq!(bench.coil(0).len() - before, WAVE_RATE as usize / 10);
        // And it does not try to make up for it afterwards.
        bench.hold(420, &[80, 0, 0]);
        assert_eq!(bench.coil(0).len() - before, WAVE_RATE as usize / 10 + 960);
    }

    #[test]
    fn the_tone_ends_with_the_controller() {
        let mut bench = Bench::with(Coils::Two);
        bench.watch(0);
        bench.hold_through(0, 100, &[80, 0, 0]);
        *bench.fail_poll.borrow_mut() = true;
        bench.engine.poll(Duration::ZERO);
        let made = bench.coil(0).len();
        // It is looked for again a second later, and found.
        bench.hold_through(1_000, 1_200, &[80, 0, 0]);
        assert_eq!(bench.log().iter().filter(|line| *line == "closed").count(), 1);
        // The controller that is found again gets a tone that starts from nothing.
        let again = bench.coil(0);
        assert!(again.len() > made);
        assert_eq!(again[made], 0.0);
        assert_eq!(bench.log().iter().filter(|line| *line == "wave").count(), 2);
    }

    #[test]
    fn no_controller_is_opened_until_a_page_asks() {
        let mut bench = Bench::new();
        bench.engine.step(bench.at(0));
        bench.engine.step(bench.at(5_000));
        assert!(bench.log().is_empty());
        bench.watch(5_100);
        assert_eq!(bench.log(), ["open"]);
    }

    #[test]
    fn a_hold_runs_while_the_page_asks_and_ends_when_it_stops() {
        let mut bench = Bench::new();
        bench.watch(0);
        bench.hold(10, &[80, 0, 0]);
        bench.hold(160, &[80, 0, 0]);
        bench.hold(310, &[80, 0, 0]);
        assert_eq!(bench.take_log(), ["open", "apply [80, 0, 0]"], "the same level is applied once");
        // The page falls silent on the motors but still polls: the hold runs out by itself.
        bench.watch(700);
        assert_eq!(bench.log(), [] as [&str; 0], "310 + 500 ms is not over yet");
        bench.watch(820);
        assert_eq!(bench.take_log(), ["stop"]);
        assert!(bench.engine.view().contains("Released: the page stopped asking."));
    }

    #[test]
    fn letting_go_stops_at_once() {
        let mut bench = Bench::new();
        bench.watch(0);
        bench.hold(10, &[0, 60, 0]);
        bench.stop(90);
        assert_eq!(bench.take_log(), ["open", "apply [0, 60, 0]", "stop"]);
    }

    #[test]
    fn a_late_hold_does_not_undo_a_stop() {
        let mut bench = Bench::new();
        bench.watch(0);
        bench.hold(10, &[70, 0, 0]);
        let late = bench.seq; // a second request of the same age, still on its way
        bench.stop(50);
        bench.engine.handle(Command::Hold { seq: late, levels: vec![70, 0, 0] }, bench.at(60));
        bench.engine.step(bench.at(60));
        assert_eq!(bench.take_log(), ["open", "apply [70, 0, 0]", "stop"]);
    }

    #[test]
    fn a_hold_is_cut_at_the_longest_run_and_must_be_let_go() {
        let mut bench = Bench::new();
        bench.watch(0);
        let mut ms = 0;
        while ms <= 6_000 {
            bench.hold(ms, &[100, 0, 0]);
            ms += 100;
        }
        assert_eq!(bench.take_log(), ["open", "apply [100, 0, 0]", "stop"]);
        assert!(bench.engine.view().contains("\"tripped\":true"));
        assert!(bench.engine.view().contains("Stopped after 5 s"));
        // Still pressed: nothing starts again.
        bench.hold(6_100, &[100, 0, 0]);
        assert!(bench.log().is_empty());
        // Let go, wait, press again.
        bench.stop(6_200);
        bench.watch(6_800);
        assert!(bench.engine.view().contains("\"tripped\":false"));
        bench.hold(6_900, &[100, 0, 0]);
        assert_eq!(bench.take_log(), ["apply [100, 0, 0]"]);
    }

    #[test]
    fn a_pulse_ends_by_itself_and_is_never_longer_than_allowed() {
        let mut bench = Bench::new();
        bench.watch(0);
        let seq = bench.next_seq();
        let pulse = Command::Pulse { seq, levels: vec![0, 0, 250], length: Duration::from_secs(60) };
        bench.engine.handle(pulse, bench.at(10));
        bench.engine.step(bench.at(10));
        bench.watch(1_900);
        assert_eq!(bench.take_log(), ["open", "apply [0, 0, 100]"], "levels are capped at 100 %");
        bench.watch(2_020);
        assert_eq!(bench.take_log(), ["stop"]);
    }

    #[test]
    fn the_count_test_gives_each_motor_of_the_first_group_its_number_of_pulses() {
        let steps = count_plan(&three_actuators(), &[30, 0, 90], QUICK);
        let on: Vec<&Step> = steps.iter().filter(|s| s.levels.iter().any(|l| *l > 0)).collect();
        let levels: Vec<Vec<u8>> = on.iter().map(|s| s.levels.clone()).collect();
        // One at its own strength, two at the default because its slider is at zero; the
        // actuator of the other group is left out.
        assert_eq!(levels, [vec![30, 0, 0], vec![0, 80, 0], vec![0, 80, 0]]);
        assert_eq!(on[2].label, "Two: pulse 2 of 2");
        assert!(on.iter().all(|s| s.length == QUICK.on));

        let mut bench = Bench::new();
        bench.watch(0);
        let seq = bench.next_seq();
        bench.engine.handle(Command::Count { seq, levels: vec![30, 0, 90] }, bench.at(0));
        let mut ms = 0;
        while ms < 8_000 {
            bench.watch(ms);
            ms += 20;
        }
        assert_eq!(
            bench.take_log(),
            ["open", "apply [30, 0, 0]", "stop", "apply [0, 80, 0]", "stop", "apply [0, 80, 0]", "stop"]
        );
        assert!(bench.engine.view().contains("\"doing\":\"idle\""));
    }

    #[test]
    fn the_controller_is_let_go_when_the_page_goes_away() {
        let mut bench = Bench::new();
        bench.watch(0);
        let seq = bench.next_seq();
        bench.engine.handle(Command::Count { seq, levels: vec![50, 50, 0] }, bench.at(10));
        bench.engine.step(bench.at(10));
        assert_eq!(bench.take_log(), ["open", "apply [50, 0, 0]"]);
        // No page asks any more, in the middle of a pulse.
        bench.engine.step(bench.at(200));
        assert!(bench.log().is_empty());
        bench.engine.step(bench.at(3_100));
        assert_eq!(bench.take_log(), ["stop", "closed"]);
        assert!(bench.engine.view().contains("\"rig\":null"));
        // The plan does not pick up where it left off when a page comes back.
        bench.watch(3_200);
        assert_eq!(bench.take_log(), ["open"]);
    }

    #[test]
    fn a_controller_that_fails_is_stopped_closed_and_looked_for_again() {
        let mut bench = Bench::new();
        bench.watch(0);
        *bench.fail_apply.borrow_mut() = true;
        bench.hold(10, &[40, 0, 0]);
        assert_eq!(bench.take_log(), ["open", "stop", "closed"]);
        assert!(bench.engine.view().contains("The controller was lost: unplugged"));
        // Not again before a second has passed, and the hold does not carry over.
        *bench.fail_apply.borrow_mut() = false;
        bench.watch(500);
        assert!(bench.log().is_empty());
        bench.watch(1_100);
        assert_eq!(bench.take_log(), ["open"]);

        *bench.fail_poll.borrow_mut() = true;
        bench.engine.poll(Duration::ZERO);
        assert_eq!(bench.take_log(), ["stop", "closed"]);
    }

    #[test]
    fn requests_that_do_not_fit_are_refused() {
        let mut bench = Bench::new();
        *bench.present.borrow_mut() = false;
        bench.watch(0);
        bench.hold(10, &[40, 0, 0]);
        assert_eq!(bench.take_log(), ["open"]);
        assert!(bench.engine.view().contains("No controller is connected."));
        assert!(bench.engine.view().contains("nothing connected"));

        *bench.present.borrow_mut() = true;
        bench.watch(1_100);
        bench.hold(1_200, &[40, 0]);
        bench.hold(1_300, &[40, 0, 0, 0]);
        assert_eq!(bench.take_log(), ["open"]);
        assert!(bench.engine.view().contains("does not fit this controller"));
    }

    #[test]
    fn what_was_felt_is_kept_and_checked() {
        let mut bench = Bench::new();
        bench.watch(0);
        let felt = |actuator: &str, places: &str| Command::Felt {
            actuator: actuator.to_string(),
            places: places.to_string(),
        };
        bench.engine.handle(felt("one", "left-grip,left-trigger"), bench.at(10));
        bench.engine.handle(felt("two", "nothing"), bench.at(20));
        bench.engine.handle(felt("one", "right-grip"), bench.at(30));
        bench.engine.handle(felt("nobody", "left-grip"), bench.at(40));
        bench.engine.handle(felt("two", "somewhere"), bench.at(50));
        assert_eq!(
            bench.engine.felt(),
            [("two".to_string(), "nothing".to_string()), ("one".to_string(), "right-grip".to_string())]
        );
        bench.engine.handle(felt("two", "unset"), bench.at(60));
        assert_eq!(bench.engine.felt(), [("one".to_string(), "right-grip".to_string())]);
        assert!(bench.engine.view().contains("\"felt\":{\"one\":\"right-grip\"}"));
    }

    /// A strict enough JSON reader to tell a well-formed document from a broken one.
    fn json_value(text: &[u8], mut at: usize) -> Option<usize> {
        let skip = |mut at: usize| {
            while text.get(at).is_some_and(|b| b.is_ascii_whitespace()) {
                at += 1;
            }
            at
        };
        at = skip(at);
        match *text.get(at)? {
            b'{' | b'[' => {
                let (close, object) = if text[at] == b'{' { (b'}', true) } else { (b']', false) };
                at = skip(at + 1);
                if text.get(at) == Some(&close) {
                    return Some(at + 1);
                }
                loop {
                    if object {
                        at = skip(json_value(text, at).filter(|_| text[skip(at)] == b'"')?);
                        if text.get(at) != Some(&b':') {
                            return None;
                        }
                        at += 1;
                    }
                    at = skip(json_value(text, at)?);
                    match *text.get(at)? {
                        b',' => at += 1,
                        b if b == close => return Some(at + 1),
                        _ => return None,
                    }
                }
            }
            b'"' => {
                at += 1;
                loop {
                    match *text.get(at)? {
                        b'"' => return Some(at + 1),
                        b'\\' => at += 2,
                        b if b < 0x20 => return None,
                        _ => at += 1,
                    }
                }
            }
            _ => {
                let end =
                    text[at..].iter().position(|b| b",]} \n".contains(b)).map_or(text.len(), |n| at + n);
                let word = std::str::from_utf8(&text[at..end]).ok()?;
                (matches!(word, "true" | "false" | "null") || word.parse::<f64>().is_ok()).then_some(end)
            }
        }
    }

    fn is_json(text: &str) -> bool {
        json_value(text.as_bytes(), 0) == Some(text.len())
    }

    #[test]
    fn the_json_checker_can_tell_good_from_bad() {
        assert!(is_json("{\"a\":[1,2,{\"b\":null}],\"c\":\"x\\\"y\",\"d\":true}"));
        assert!(is_json("[]"));
        assert!(!is_json("{\"a\":1,}"));
        assert!(!is_json("{\"a\" 1}"));
        assert!(!is_json("{a:1}"));
        assert!(!is_json("[1,2"));
        assert!(!is_json("\"line\nbreak\""));
        assert!(!is_json("{} x"));
    }

    #[test]
    fn the_view_is_json_whatever_the_controller_is_called() {
        let mut bench = Bench::new();
        assert!(is_json(&bench.engine.view()), "{}", bench.engine.view());
        bench.watch(0);
        bench.hold(10, &[10, 20, 30]);
        bench.engine.handle(Command::Felt { actuator: "one".into(), places: "nothing".into() }, bench.at(20));
        let view = bench.engine.view();
        assert!(is_json(&view), "{view}");
        assert!(view.contains("\"title\":\"fake \\\"pad\\\" <b>\""));
        assert!(view.contains("\"levels\":[10,20,30]"));
        assert!(view.contains("[\"Battery\",\"50 %\\n\"]"));
        assert!(view.contains("\"sensors\":{\"axes\":[[\"LX\",128],[\"LT\",0]],\"buttons\":[\"A\"]}"));
        assert!(view.contains("\"doing\":\"hold\""));
        assert!(view.contains("\"max_run_ms\":5000"));
    }

    fn site() -> (Site, mpsc::Receiver<Command>) {
        let (sender, receiver) = mpsc::channel();
        let site = Site {
            port: 4711,
            key: "0123456789abcdef".to_string(),
            view: Mutex::new("{\"rig\":null}".to_string()),
            commands: Mutex::new(sender),
        };
        (site, receiver)
    }

    fn request(method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> Request {
        Request {
            method: method.to_string(),
            path: path.to_string(),
            headers: headers.iter().map(|(n, v)| (n.to_string(), v.to_string())).collect(),
            body: body.to_string(),
        }
    }

    const HOST: (&str, &str) = ("host", "127.0.0.1:4711");
    const KEY: (&str, &str) = ("x-pad-haptics-key", "0123456789abcdef");

    #[test]
    fn the_page_is_public_but_carries_no_key() {
        let (site, commands) = site();
        for path in ["/", "/ui.css", "/ui.js"] {
            let reply = route(&request("GET", path, &[HOST], ""), &site);
            assert_eq!(reply.status, 200, "{path}");
            assert!(!reply.body.contains(&site.key));
        }
        assert_eq!(route(&request("GET", "/", &[("host", "localhost:4711")], ""), &site).status, 200);
        assert_eq!(route(&request("GET", "/nothing", &[HOST], ""), &site).status, 404);
        assert_eq!(route(&request("DELETE", "/", &[HOST], ""), &site).status, 405);
        assert!(commands.try_recv().is_err(), "none of this reaches the engine");
    }

    #[test]
    fn nothing_is_answered_under_a_foreign_name() {
        let (site, commands) = site();
        for host in ["evil.example:4711", "127.0.0.1:4712", "127.0.0.1", ""] {
            let reply = route(&request("GET", "/state", &[("host", host), KEY], ""), &site);
            assert_eq!(reply.status, 421, "{host}");
        }
        assert_eq!(route(&request("GET", "/", &[], ""), &site).status, 421);
        assert!(commands.try_recv().is_err());
    }

    #[test]
    fn the_motors_want_the_key() {
        let (site, commands) = site();
        let body = "op=hold&n=5&l=10,0";
        assert_eq!(route(&request("GET", "/state", &[HOST], ""), &site).status, 403);
        assert_eq!(route(&request("POST", "/do", &[HOST], body), &site).status, 403);
        let wrong = ("x-pad-haptics-key", "0123456789abcdeX");
        assert_eq!(route(&request("POST", "/do", &[HOST, wrong], body), &site).status, 403);
        let short = ("x-pad-haptics-key", "0123");
        assert_eq!(route(&request("POST", "/do", &[HOST, short], body), &site).status, 403);
        assert!(commands.try_recv().is_err());

        let reply = route(&request("GET", "/state", &[HOST, KEY], ""), &site);
        assert_eq!((reply.status, reply.body.as_str()), (200, "{\"rig\":null}"));
        assert_eq!(commands.try_recv(), Ok(Command::Seen));
        assert_eq!(route(&request("POST", "/do", &[HOST, KEY], body), &site).status, 200);
        assert_eq!(commands.try_recv(), Ok(Command::Hold { seq: 5, levels: vec![10, 0] }));
    }

    #[test]
    fn another_page_cannot_use_the_key() {
        let (site, commands) = site();
        let body = "op=stop&n=1";
        let foreign = ("origin", "https://evil.example");
        assert_eq!(route(&request("POST", "/do", &[HOST, KEY, foreign], body), &site).status, 403);
        let lookalike = ("origin", "http://127.0.0.1:4711.evil.example");
        assert_eq!(route(&request("POST", "/do", &[HOST, KEY, lookalike], body), &site).status, 403);
        assert!(commands.try_recv().is_err());
        let own = ("origin", "http://127.0.0.1:4711");
        assert_eq!(route(&request("POST", "/do", &[HOST, KEY, own], body), &site).status, 200);
        assert_eq!(commands.try_recv(), Ok(Command::Stop { seq: 1 }));
    }

    #[test]
    fn reads_what_a_page_asks_for() {
        assert_eq!(parse_command("op=stop&n=7"), Ok(Command::Stop { seq: 7 }));
        assert_eq!(
            parse_command("op=pulse&n=8&ms=500&l=0,80,0,0"),
            Ok(Command::Pulse { seq: 8, levels: vec![0, 80, 0, 0], length: Duration::from_millis(500) })
        );
        assert_eq!(parse_command("op=count&n=9&l=1,2"), Ok(Command::Count { seq: 9, levels: vec![1, 2] }));
        assert_eq!(parse_command("op=pitch&hz=120&n=10"), Ok(Command::Pitch { hz: 120 }));
        assert!(parse_command("op=pitch&hz=high").is_err());
        assert_eq!(
            parse_command("op=felt&a=left-grip&v=left-grip,left-trigger"),
            Ok(Command::Felt { actuator: "left-grip".into(), places: "left-grip,left-trigger".into() })
        );
        for bad in [
            "",
            "op=fly&n=1",
            "op=stop",
            "op=stop&n=soon",
            "op=hold&n=1",
            "op=hold&n=1&l=",
            "op=hold&n=1&l=1,x",
            "op=hold&n=1&l=300",
            "op=hold&n=1&l=-1",
            "op=pulse&n=1&l=1",
            "op=felt&a=Left Grip&v=nothing",
            "op=felt&a=left-grip&v=<script>",
            "op=felt&a=left-grip",
        ] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn reads_requests_and_refuses_oversized_ones() {
        let text = "POST /do?x=1 HTTP/1.1\r\nHost: 127.0.0.1:4711\r\nX-Pad-Haptics-Key:  abc \r\nContent-Length: 11\r\n\r\nop=stop&n=1 and more";
        let request = read_request(&mut text.as_bytes()).unwrap();
        assert_eq!((request.method.as_str(), request.path.as_str()), ("POST", "/do"));
        assert_eq!(request.header("x-pad-haptics-key"), Some("abc"));
        assert_eq!(request.body, "op=stop&n=1");

        assert_eq!(read_request(&mut "GET / HTTP/1.1\r\n".as_bytes()), Err(400), "cut off");
        assert_eq!(read_request(&mut "GET /\r\n\r\n".as_bytes()), Err(400));
        assert_eq!(read_request(&mut "GET / SPDY/3\r\n\r\n".as_bytes()), Err(400));
        let long = format!("GET / HTTP/1.1\r\nX: {}\r\n\r\n", "a".repeat(MAX_HEAD + 1024));
        assert_eq!(read_request(&mut long.as_bytes()), Err(431));
        let big = format!("POST /do HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY + 1);
        assert_eq!(read_request(&mut big.as_bytes()), Err(413));
        assert_eq!(
            read_request(&mut "POST /do HTTP/1.1\r\nContent-Length: 5\r\n\r\nab".as_bytes()),
            Err(400)
        );
        assert_eq!(read_request(&mut "POST /do HTTP/1.1\r\nContent-Length: x\r\n\r\n".as_bytes()), Err(400));
    }

    #[test]
    fn replies_forbid_loading_anything_from_elsewhere() {
        let bytes = encode(&Reply::text(200, "hello"));
        let text = String::from_utf8(bytes).unwrap();
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"));
        assert!(text.contains("\r\nContent-Length: 5\r\n"));
        assert!(text.contains("default-src 'none'"));
        assert!(text.contains("frame-ancestors 'none'"));
        assert!(text.contains("Cache-Control: no-store"));
        assert!(text.ends_with("\r\n\r\nhello"));
        // No header invites other origins in.
        assert!(!text.to_ascii_lowercase().contains("access-control-allow"));
    }

    #[test]
    fn the_page_puts_nothing_from_the_controller_into_markup() {
        // Names come from devices, so the script may only ever set them as text.
        for forbidden in ["innerHTML", "outerHTML", "insertAdjacentHTML", "document.write", "eval("] {
            assert!(!SCRIPT.contains(forbidden), "{forbidden}");
        }
        // The policy forbids inline script and style; the page must not need them.
        assert!(!PAGE.contains("<style") && !PAGE.contains("style=\""));
        assert!(!PAGE.contains("onclick=") && PAGE.contains("<script src=\"/ui.js\"></script>"));
    }
}
