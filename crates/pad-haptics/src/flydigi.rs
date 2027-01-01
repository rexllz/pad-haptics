//! Flydigi's Apex 6 controllers with coils in their grips, as a [`Rig`].
//!
//! These controllers are no sound card. Their coils take a stream of samples over the
//! vendor channel: a thousand instants a second, eight in a report, a report every eight
//! milliseconds. Before that the coils are told to follow the stream, and from then on the
//! controller no longer plays a game's rumble on them.
//!
//! So the stream steps aside for a game: the moment a game rumbles the coils are given
//! back, and the game keeps them for a while after. They are also given back on every way
//! out, and once more whenever a controller is opened, in case a run before this one died.
//!
//! Experimental: see `docs/controllers.md`.

use std::collections::VecDeque;
use std::io;
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use flydigi_proto::{
    self as proto, Answer, Cleared, Coils, Follow, INSTANTS, Info, Power, ask_info, ask_status, follow, wave,
};
use haptic_signal::{Place, Takes};
use hid_topology::{Reports, TopLevel};

use crate::discover::{Channel, Pad, ff};
use crate::evdev::{Rumble, Triggers, Watch};
use crate::hidraw::{Out, Port};
use crate::journal::{Dir, Journal};
use crate::magnitude;
use crate::rig::{
    Actuator, KERNEL_ACTUATORS, KERNEL_EFFECT_MS, KnownRumble, Pressed, Reads, Rig, Sensors, TRIGGER_AXES,
    WAVE_RATE, Watching, WaveOut, presses_of, watching,
};

const GROUP: &str = "Coils (a stream of samples)";

const fn coil(id: &'static str, label: &'static str, carries: &'static [Place]) -> Actuator {
    Actuator { id, label, place: id, group: GROUP, carries, takes: Takes::Waveform }
}

/// One coil in every grip.
const GRIPS: [Actuator; 2] = [
    coil("left-grip", "Left grip (coil)", &[Place::LeftGrip]),
    coil("right-grip", "Right grip (coil)", &[Place::RightGrip]),
];
/// One coil in every trigger. The controller takes one waveform for the two of them, so
/// what each is given is added up; a trigger that is not held is given nothing.
const TRIGGERS: [Actuator; 2] = [
    coil("left-trigger", "Left trigger (coil)", &[Place::LeftTrigger]),
    coil("right-trigger", "Right trigger (coil)", &[Place::RightTrigger]),
];

/// Time between two reports of the stream: the instants of one report at the pace the
/// controller plays them.
const REPORT: Duration = Duration::from_millis(1_000 * INSTANTS as u64 / proto::RATE as u64);
const SETTLE: Duration = Duration::from_millis(proto::SETTLE_MS);
/// A game keeps the coils this long after it last rumbled. While they follow the stream
/// its rumble is not played, so they are not taken back between two hits of a fight. An
/// assumption until it is tried with games.
const GAME_KEEPS: Duration = Duration::from_secs(10);
/// How often the game's rumble is looked at while the game has the coils.
const GAME_LOOK: Duration = Duration::from_millis(50);
/// After this long with nothing to play the coils go back to the controller, which then is
/// as it was before this program came. The first sound after that is late by the time the
/// switch takes.
const IDLE_BACK: Duration = Duration::from_secs(10);
/// How often the stream looks up while nothing happens at all.
const IDLE_LOOK: Duration = Duration::from_secs(1);
/// After a silence this long the switch is said again before the next sound. A controller
/// that went to sleep and woke up in between has forgotten it.
const SAY_AGAIN_AFTER: Duration = Duration::from_secs(2);
/// Reports of rest after the last sound, so that no coil is left pushed to one side.
/// Rest is not sent on and on: the coils are said to hum from that.
const RESTS_AFTER: u8 = 2;
/// How long the controller is given to say what it is.
const ANSWER_WAIT: Duration = Duration::from_millis(600);
/// How long the stream is given to hand the coils back when it is told to end.
const STOP_WAIT: Duration = Duration::from_millis(500);
/// How often the controller is asked whether another program took it over.
const STATUS_EVERY: Duration = Duration::from_secs(5);

/// Samples of a waveform for one instant of the stream.
const PER_INSTANT: usize = (WAVE_RATE / proto::RATE) as usize;
/// Length of the filter that comes before samples are left out: two and a half
/// milliseconds on either side.
const TAPS: usize = 5 * PER_INSTANT + 1;
/// The filter lets through what is below this, in hertz. A stream of a thousand instants a
/// second cannot carry more than five hundred, and what a waveform has above that would
/// come out as a pitch that was never in it.
const PASS_HZ: f32 = 500.0;

/// The transport takes a frame of this protocol once the protocol has cleared it.
impl crate::hidraw::Cleared for flydigi_proto::Cleared {
    fn bytes(&self) -> &[u8] {
        self.bytes()
    }
}

/// Whether a raw channel is the vendor channel of this family.
pub fn is_channel(channel: &Channel) -> bool {
    let own = [TopLevel { page: proto::CHANNEL.0, usage: proto::CHANNEL.1 }];
    channel.id.is_some_and(|id| id.vendor == proto::VENDOR && id.product == proto::APEX_6)
        && channel.info.own == own
}

/// Whether the reports a channel declares are the ones this protocol uses: one kind in each
/// direction, without an id.
fn takes_these_reports(reports: &Reports) -> bool {
    reports.input == [(0, proto::BODY)] && reports.output == [(0, proto::BODY)] && reports.feature.is_empty()
}

/// Three waveforms at the pace of sound, brought down to the pace of the stream.
struct Thinner {
    taps: Vec<f32>,
    /// The last `TAPS` samples of each waveform, twice in a row, so that they can always
    /// be read in one piece.
    past: [Vec<f32>; 3],
    at: usize,
    since: usize,
}

impl Thinner {
    fn new() -> Thinner {
        let middle = (TAPS / 2) as f32;
        let turn = std::f32::consts::TAU * PASS_HZ / WAVE_RATE as f32;
        let mut taps: Vec<f32> = (0..TAPS)
            .map(|i| {
                let x = i as f32 - middle;
                let ideal = if x == 0.0 {
                    turn / std::f32::consts::PI
                } else {
                    (turn * x).sin() / (std::f32::consts::PI * x)
                };
                let window = 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (TAPS - 1) as f32).cos();
                ideal * window
            })
            .collect();
        let sum: f32 = taps.iter().sum();
        taps.iter_mut().for_each(|tap| *tap /= sum);
        Thinner { taps, past: std::array::from_fn(|_| vec![0.0; 2 * TAPS]), at: 0, since: 0 }
    }

    /// Take one sample of each waveform. Every `PER_INSTANT` samples an instant comes out.
    fn push(&mut self, samples: [f32; 3]) -> Option<[f32; 3]> {
        for (past, sample) in self.past.iter_mut().zip(samples) {
            let sample = if sample.is_finite() { sample } else { 0.0 };
            past[self.at] = sample;
            past[self.at + TAPS] = sample;
        }
        self.at = (self.at + 1) % TAPS;
        self.since += 1;
        if self.since < PER_INSTANT {
            return None;
        }
        self.since = 0;
        Some(std::array::from_fn(|lane| {
            self.past[lane][self.at..self.at + TAPS]
                .iter()
                .zip(&self.taps)
                .map(|(sample, tap)| sample * tap)
                .sum()
        }))
    }
}

/// One instant of the stream: the triggers' waveform, the left grip and the right grip.
type Instants = [f32; 3];

fn rests(instant: &Instants) -> bool {
    proto::trigger_rests(instant[0]) && proto::grip_rests(instant[1]) && proto::grip_rests(instant[2])
}

/// How the stream went.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Tally {
    /// Reports that moved a coil.
    reports: u64,
    /// Instants that were never sent: they arrived while a game had the coils, or late.
    left_out: u64,
    /// Instants of rest put into a report because the sound had not arrived yet.
    filled_in: u64,
    to_stream: u32,
    to_controller: u32,
}

/// The sizes of this many pieces of sound are remembered.
const PIECES: usize = 16;
/// Never more than this waits before the first report, in instants, however large the
/// pieces are in which the sound arrives.
const START_AT_MOST: usize = 64;
/// Instants in hand beyond the largest piece, for a piece that comes a little late.
const IN_HAND: usize = 3;

/// What the stream, the one who feeds it and the rig have in common.
struct State {
    waiting: VecDeque<Instants>,
    /// The sizes of the last pieces of sound, in instants. Sound arrives in pieces, and
    /// what waits has to last from one to the next.
    pieces: [usize; PIECES],
    piece: usize,
    /// Nobody feeds the stream any more: give the coils back and end.
    closed: bool,
    /// This program plays the kernel's rumble itself, which needs the coils.
    keep_off: bool,
    /// The effect of this program's own rumble, which is not a game's.
    own: Option<u16>,
    /// A game has the coils.
    game: bool,
    /// The controller was away and is back: it has forgotten what its coils follow.
    forgot: bool,
    /// What was said to the controller, for the record.
    said: Vec<(&'static str, Vec<u8>)>,
    tally: Tally,
    /// Why the stream ended by itself.
    ended: Option<String>,
}

impl State {
    /// How many instants wait before the first report after a silence: enough to last
    /// until the next piece of sound arrives.
    fn start_at(&self) -> usize {
        let largest = self.pieces.iter().copied().max().unwrap_or(0);
        (largest + INSTANTS + IN_HAND).clamp(2 * INSTANTS, START_AT_MOST)
    }

    /// Never more than this waits: what is older is late.
    fn most(&self) -> usize {
        2 * self.start_at() + INSTANTS
    }

    fn leave_out(&mut self, count: usize) {
        self.waiting.drain(..count);
        self.tally.left_out += count as u64;
    }

    /// Take in one piece of sound, already at the pace of the stream.
    fn take_in(&mut self, piece: &[Instants]) {
        self.pieces[self.piece] = piece.len();
        self.piece = (self.piece + 1) % PIECES;
        self.waiting.extend(piece.iter().copied());
        let most = self.most();
        if self.waiting.len() > most {
            let late = self.waiting.len() - most;
            self.leave_out(late);
        }
    }

    /// Whether there is anything to play. Rest at the front is not worth waiting behind.
    fn has_sound(&mut self) -> bool {
        while self.waiting.front().is_some_and(rests) {
            self.waiting.pop_front();
        }
        !self.waiting.is_empty()
    }
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
}

impl Shared {
    fn new() -> Shared {
        Shared {
            state: Mutex::new(State {
                waiting: VecDeque::new(),
                pieces: [0; PIECES],
                piece: 0,
                closed: false,
                keep_off: false,
                own: None,
                game: false,
                forgot: false,
                said: Vec::new(),
                tally: Tally::default(),
                ended: None,
            }),
            wake: Condvar::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn close(&self) {
        self.lock().closed = true;
        self.wake.notify_all();
    }
}

/// Where the reports of the stream go.
pub trait Wire: Send {
    fn write(&mut self, frame: &Cleared) -> io::Result<()>;
}

impl Wire for Out {
    fn write(&mut self, frame: &Cleared) -> io::Result<()> {
        Out::write(self, frame)
    }
}

/// What the stream does next.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Wait {
    Until(Instant),
    /// Until sound arrives, and no longer than this.
    ForSound(Duration),
    Done,
}

/// Sends the stream at the controller's pace, and switches the coils over and back.
struct Sender {
    wire: Box<dyn Wire>,
    watch: Box<dyn Watching + Send>,
    shared: Arc<Shared>,
    /// The triggers have coils too.
    triggers: bool,
    /// The coils follow the stream, as far as this program knows.
    streams: bool,
    /// When the next report is due.
    next: Instant,
    /// Reports are going out, as opposed to waiting for enough sound.
    playing: bool,
    rests_owed: u8,
    /// When a coil was last moved, or the stream was switched on.
    spoke: Instant,
    game_until: Option<Instant>,
    /// The controller was told the last time that its coils are its own again.
    back: bool,
}

impl Sender {
    fn new(
        wire: Box<dyn Wire>,
        watch: Box<dyn Watching + Send>,
        shared: Arc<Shared>,
        triggers: bool,
        now: Instant,
    ) -> Sender {
        Sender {
            wire,
            watch,
            shared,
            triggers,
            streams: false,
            next: now,
            playing: false,
            rests_owed: 0,
            spoke: now,
            game_until: None,
            back: true,
        }
    }

    fn say(&mut self, frame: &Cleared, name: &'static str) -> io::Result<()> {
        self.shared.lock().said.push((name, frame.bytes().to_vec()));
        self.wire.write(frame)
    }

    /// Tell the coils to follow the stream. The triggers first, as the vendor's own
    /// program does it.
    fn say_stream(&mut self) -> io::Result<()> {
        if self.triggers {
            self.say(&follow(Coils::Triggers, Follow::Stream), "triggers follow the stream")?;
        } else {
            self.say(&follow(Coils::Triggers, Follow::Stored), "triggers stay with the controller")?;
        }
        self.say(&follow(Coils::Grips, Follow::Stream), "grips follow the stream")
    }

    fn take_over(&mut self, now: Instant) -> io::Result<()> {
        // From the first word on the controller may be in between, so it is told to go
        // back whatever happens next.
        self.streams = true;
        self.back = false;
        self.say_stream()?;
        self.next = now + SETTLE;
        self.playing = false;
        self.rests_owed = 0;
        self.spoke = now;
        self.shared.lock().tally.to_stream += 1;
        Ok(())
    }

    /// Give the coils back to the controller. Both halves are said even when the first
    /// fails.
    fn give_back(&mut self) {
        if self.rests_owed > 0 {
            let _ = self.wire.write(&wave(&[[0.0; 2]; INSTANTS], self.triggers.then_some(&[0.0; INSTANTS])));
            self.rests_owed = 0;
        }
        let triggers = self.say(&follow(Coils::Triggers, Follow::Stored), "triggers back to the controller");
        let grips = self.say(&follow(Coils::Grips, Follow::Stored), "grips back to the controller");
        self.streams = false;
        self.playing = false;
        self.back = triggers.is_ok() && grips.is_ok();
        self.shared.lock().tally.to_controller += 1;
    }

    fn end(&mut self, why: io::Error) -> Wait {
        self.shared.lock().ended = Some(format!("writing to the controller failed: {why}"));
        Wait::Done
    }

    /// Do what is due at `now`, and say when to come back.
    fn step(&mut self, now: Instant) -> Wait {
        let (closed, keep_off, own) = {
            let state = self.shared.lock();
            (state.closed, state.keep_off, state.own)
        };
        // A controller that is gone is found out by the next write.
        if let Ok(true) = self.watch.driven(own, now) {
            self.game_until = Some(now + GAME_KEEPS);
        }
        let game = self.game_until.is_some_and(|until| now < until);
        let may = !closed && !keep_off && !game;
        let wanted = {
            let mut state = self.shared.lock();
            state.game = game;
            if self.streams {
                may && now.saturating_duration_since(self.spoke) < IDLE_BACK
            } else {
                may && state.has_sound()
            }
        };
        if self.streams && !wanted {
            self.give_back();
        } else if !self.streams
            && wanted
            && let Err(why) = self.take_over(now)
        {
            return self.end(why);
        }
        if closed {
            return Wait::Done;
        }
        if !self.streams {
            if !may {
                // What arrives while the coils are not this program's is not kept for later.
                let mut state = self.shared.lock();
                let all = state.waiting.len();
                state.leave_out(all);
            }
            return if game { Wait::Until(now + GAME_LOOK) } else { Wait::ForSound(IDLE_LOOK) };
        }
        if now < self.next {
            return Wait::Until(self.next);
        }
        // A report is due. After a long sleep the ones that were missed are not sent in a
        // row: the controller plays at its own pace.
        if now.saturating_duration_since(self.next) > 2 * REPORT {
            self.next = now;
        }
        self.next += REPORT;
        let mut grips = [[0.0f32; 2]; INSTANTS];
        let mut triggers = [0.0f32; INSTANTS];
        {
            let mut state = self.shared.lock();
            if !self.playing && state.waiting.len() >= state.start_at() {
                // What is older than needed to last until the next piece would only be late.
                let extra = state.waiting.len() - state.start_at();
                state.leave_out(extra);
                self.playing = true;
            }
            if self.playing {
                let mut taken = 0;
                while taken < INSTANTS
                    && let Some([trigger, left, right]) = state.waiting.pop_front()
                {
                    triggers[taken] = trigger;
                    grips[taken] = [left, right];
                    taken += 1;
                }
                if taken < INSTANTS {
                    // The sound ended, or it is late. Either way it starts again with
                    // enough in hand.
                    self.playing = false;
                    state.tally.filled_in += (INSTANTS - taken) as u64;
                }
            }
        }
        let report = wave(&grips, self.triggers.then_some(&triggers));
        let sent = if !report.rests() {
            let forgot = std::mem::take(&mut self.shared.lock().forgot);
            let again = if forgot || now.saturating_duration_since(self.spoke) >= SAY_AGAIN_AFTER {
                self.say_stream()
            } else {
                Ok(())
            };
            self.rests_owed = RESTS_AFTER;
            self.spoke = now;
            self.shared.lock().tally.reports += 1;
            again.and_then(|()| self.wire.write(&report))
        } else if self.rests_owed > 0 {
            self.rests_owed -= 1;
            self.wire.write(&report)
        } else {
            Ok(())
        };
        match sent {
            Ok(()) => Wait::Until(self.next),
            Err(why) => self.end(why),
        }
    }

    /// Run until the stream is closed or the controller is gone, then say whether the
    /// coils are known to be the controller's own again.
    fn run(mut self, done: mpsc::Sender<bool>) {
        loop {
            match self.step(Instant::now()) {
                Wait::Done => break,
                Wait::Until(when) => thread::sleep(when.saturating_duration_since(Instant::now())),
                Wait::ForSound(longest) => {
                    let state = self.shared.lock();
                    let _ = self.shared.wake.wait_timeout_while(state, longest, |state| {
                        state.waiting.is_empty() && !state.closed
                    });
                }
            }
        }
        let _ = done.send(self.finish());
    }

    /// The last thing a stream does, however it ended: give the coils back if it still has
    /// them. Whether they are known to be the controller's own again.
    fn finish(&mut self) -> bool {
        if self.streams {
            self.give_back();
        }
        self.back
    }
}

impl Drop for Sender {
    fn drop(&mut self) {
        // Reached with the coils still on the stream only when something went badly wrong.
        if self.streams {
            self.give_back();
        }
    }
}

/// Takes waveforms for the coils and hands them to the stream.
struct Waves {
    shared: Arc<Shared>,
    thinner: Thinner,
    /// Waveforms that arrive for every instant: two for the grips, and two more when the
    /// triggers have coils.
    lanes: usize,
    made: Vec<Instants>,
}

impl WaveOut for Waves {
    fn write(&mut self, samples: &[f32]) {
        self.made.clear();
        for instant in samples.chunks_exact(self.lanes) {
            // The two triggers share one waveform. Each is only given something while it
            // is held, so adding them up gives every held trigger its own part.
            let triggers = if self.lanes == 4 { instant[2] + instant[3] } else { 0.0 };
            if let Some(thin) = self.thinner.push([triggers, instant[0], instant[1]]) {
                self.made.push(thin);
            }
        }
        let mut state = self.shared.lock();
        if state.closed || state.ended.is_some() {
            return;
        }
        state.take_in(&self.made);
        drop(state);
        self.shared.wake.notify_all();
    }

    fn facts(&self) -> Vec<(String, String)> {
        vec![("Waveform".to_string(), stream_text(&self.shared.lock()))]
    }
}

impl Drop for Waves {
    fn drop(&mut self) {
        // Nobody feeds the stream any more: the coils go back to the controller.
        self.shared.close();
    }
}

fn stream_text(state: &State) -> String {
    let tally = &state.tally;
    let mut text = format!(
        "{} reports moved a coil; {} ms left out, {} ms of rest filled in; the coils were switched to the \
         stream {} times and back {} times",
        tally.reports, tally.left_out, tally.filled_in, tally.to_stream, tally.to_controller
    );
    if let Some(why) = &state.ended {
        text.push_str(&format!("; ended: {why}"));
    }
    text
}

/// The vendor channel as the rig uses it: a question now and then, and the answers.
pub trait Line {
    fn write(&mut self, frame: &Cleared) -> io::Result<()>;
    /// The next report, or `None` when none arrives in time.
    fn read(&mut self, timeout: Duration) -> Option<Vec<u8>>;
}

impl Line for Port {
    fn write(&mut self, frame: &Cleared) -> io::Result<()> {
        Port::write(self, frame, Duration::ZERO)
    }

    fn read(&mut self, timeout: Duration) -> Option<Vec<u8>> {
        Port::read(self, timeout)
    }
}

/// What a stream needs of a controller: a way to write to it, and a look at its rumble.
pub trait Parts {
    fn wire(&mut self) -> Result<Box<dyn Wire>, String>;
    fn watch(&mut self) -> Result<Box<dyn Watching + Send>, String>;
}

struct Nodes {
    channel: PathBuf,
    rumble: PathBuf,
}

impl Parts for Nodes {
    fn wire(&mut self) -> Result<Box<dyn Wire>, String> {
        let out =
            Out::open(&self.channel).map_err(|e| format!("cannot open {}: {e}", self.channel.display()))?;
        Ok(Box::new(out))
    }

    fn watch(&mut self) -> Result<Box<dyn Watching + Send>, String> {
        let watch =
            Watch::open(&self.rumble).map_err(|e| format!("cannot watch {}: {e}", self.rumble.display()))?;
        Ok(Box::new(watch))
    }
}

/// A stream that runs, as the rig sees it.
struct Stream {
    shared: Arc<Shared>,
    /// Says once whether the coils are the controller's own again.
    done: Receiver<bool>,
}

pub struct FlydigiRig {
    title: String,
    node: PathBuf,
    line: Box<dyn Line>,
    journal: Journal,
    info: Info,
    parts: Box<dyn Parts>,
    kernel: Option<Box<dyn KnownRumble>>,
    watch: Option<Box<dyn Watching>>,
    reads: Option<Box<dyn Reads>>,
    /// The input device that games read.
    input: Option<PathBuf>,
    rumble: (u8, u8),
    stream: Option<Stream>,
    /// How the last stream went, once it has ended.
    last_stream: Option<String>,
    /// Switches the controller said it took, and the reason of the last it refused.
    switched: u32,
    refused: Option<u8>,
    /// Another program has taken the controller over.
    taken: bool,
    asked_status: Instant,
    /// Questions about who uses it that are still without an answer. A controller that
    /// sleeps says nothing, while its receiver stays.
    unanswered: u32,
    /// When the coils were last given back from here.
    said_back: Option<Instant>,
    checked: Instant,
}

/// Ask the controller what it is. Whatever else it says in the meantime is passed over.
fn identify(line: &mut dyn Line, journal: &mut Journal) -> Result<Info, String> {
    let question = ask_info();
    journal.frame(Dir::Tx, "what are you", question.bytes(), "");
    line.write(&question).map_err(|e| format!("writing to the controller failed: {e}"))?;
    let end = Instant::now() + ANSWER_WAIT;
    while let Some(left) = end.checked_duration_since(Instant::now()) {
        let Some(report) = line.read(left) else {
            break;
        };
        if let Some(info) = Info::read(&report) {
            journal.frame(Dir::Rx, "info", &report, "");
            return Ok(info);
        }
    }
    Err("the controller did not say what it is".to_string())
}

/// Open `pad` as a Flydigi controller with coils. `None` when it is not of this family.
pub fn open(pad: &Pad, journal: &Journal) -> Option<Result<FlydigiRig, String>> {
    let channel = pad.channels.iter().find(|channel| is_channel(channel))?;
    Some(open_channel(pad, channel, journal))
}

fn open_channel(pad: &Pad, channel: &Channel, journal: &Journal) -> Result<FlydigiRig, String> {
    let node = &channel.node;
    if !channel.usable {
        return Err(format!(
            "{} cannot be opened by this user, so the coils of {} are out of reach",
            node.display(),
            pad.name
        ));
    }
    // Nothing is written to a channel that does not declare the reports of this protocol.
    if !channel.declares().is_some_and(|reports| takes_these_reports(&reports)) {
        return Err(format!(
            "{} does not declare the reports this protocol uses; nothing was sent",
            node.display()
        ));
    }
    // Without a look at the game's rumble the stream would take it away unnoticed.
    let Some(rumble_node) =
        pad.ff.iter().find(|f| f.caps.has(ff::RUMBLE) && f.usable).map(|f| f.node.clone())
    else {
        return Err(format!(
            "the rumble of {} cannot be watched, so its coils are left to the game",
            pad.name
        ));
    };
    let mut line = Port::open(node).map_err(|e| format!("cannot open {}: {e}", node.display()))?;
    let mut journal = journal.clone();
    let info = identify(&mut line, &mut journal)?;
    let parts = Nodes { channel: node.clone(), rumble: rumble_node.clone() };
    let mut rig =
        FlydigiRig::new(pad.name.clone(), node.clone(), Box::new(line), journal, info, Box::new(parts));
    rig.kernel = Rumble::open(&rumble_node).ok().map(|rumble| Box::new(rumble) as Box<dyn KnownRumble>);
    rig.watch = watching(&rumble_node);
    rig.reads = Triggers::open(&rumble_node).ok().map(|triggers| Box::new(triggers) as Box<dyn Reads>);
    rig.input = Some(rumble_node.clone());
    rig.start()?;
    Ok(rig)
}

impl FlydigiRig {
    fn new(
        title: String,
        node: PathBuf,
        line: Box<dyn Line>,
        journal: Journal,
        info: Info,
        parts: Box<dyn Parts>,
    ) -> FlydigiRig {
        FlydigiRig {
            title,
            node,
            line,
            journal,
            info,
            parts,
            kernel: None,
            watch: None,
            reads: None,
            input: None,
            rumble: (0, 0),
            stream: None,
            last_stream: None,
            switched: 0,
            refused: None,
            taken: false,
            asked_status: Instant::now(),
            unanswered: 0,
            said_back: None,
            checked: Instant::now(),
        }
    }

    /// What is done once before anything else: the coils are given back, in case a run
    /// before this one died with them, and the controller is asked who else uses it.
    fn start(&mut self) -> Result<(), String> {
        // A model whose grips have motors that turn takes no stream. It is told nothing.
        if !self.info.has_grip_coils() {
            return Err(format!(
                "{} says it has no coils in its grips: the kernel's rumble is all it takes",
                self.title
            ));
        }
        // Who uses it is asked before anything is said: a controller that another program
        // has taken over is not told a word more.
        self.ask_status();
        let end = Instant::now() + ANSWER_WAIT;
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            let Some(report) = self.line.read(left) else {
                break;
            };
            if self.hear(&report) {
                break;
            }
        }
        if self.taken {
            return Err(self.taken_text());
        }
        // A program that ended badly may have left the coils on a stream that nobody sends
        // any more, and then the controller plays no rumble. So they are given back first.
        self.say_back();
        Ok(())
    }

    fn taken_text(&self) -> String {
        format!(
            "another program has taken {} over through its vendor channel, as Steam does when the vendor's \
             own program allows it. Rumble then reaches the controller by a way that cannot be watched, so \
             its coils are left alone",
            self.title
        )
    }

    fn say(&mut self, frame: &Cleared, name: &str) -> io::Result<()> {
        self.journal.frame(Dir::Tx, name, frame.bytes(), "");
        self.line.write(frame)
    }

    /// Tell the controller that its coils are its own. Never fails: a controller that is
    /// gone needs nothing.
    fn say_back(&mut self) {
        let _ = self.say(&follow(Coils::Triggers, Follow::Stored), "triggers back to the controller");
        let _ = self.say(&follow(Coils::Grips, Follow::Stored), "grips back to the controller");
        self.said_back = Some(Instant::now());
    }

    fn ask_status(&mut self) {
        let _ = self.say(&ask_status(), "who else uses you");
        self.asked_status = Instant::now();
        self.unanswered += 1;
    }

    /// Take in one report of the controller. Whether it was the answer about who uses it.
    fn hear(&mut self, report: &[u8]) -> bool {
        match Answer::read(report) {
            Some(Answer::Switched) => self.switched += 1,
            Some(Answer::Refused(reason)) => {
                self.refused = Some(reason);
                self.journal.frame(Dir::Rx, "refused", report, "");
            }
            Some(Answer::Status { taken, .. }) => {
                if taken != self.taken {
                    self.journal.frame(Dir::Rx, "status", report, if taken { "taken over" } else { "free" });
                }
                self.taken = taken;
                // An answer after more than one question went unanswered: it slept, and
                // what it was told before is gone.
                if self.unanswered > 1
                    && let Some(stream) = &self.stream
                {
                    stream.shared.lock().forgot = true;
                    self.journal.note("woke up", "the switch is said again before the next sound");
                }
                self.unanswered = 0;
                return true;
            }
            _ => {}
        }
        false
    }

    fn coils(&self) -> usize {
        if self.info.has_trigger_coils() { 4 } else { 2 }
    }

    fn set_rumble(&mut self, strong: u8, weak: u8) -> Result<(), String> {
        let Some(kernel) = self.kernel.as_mut() else {
            return Ok(());
        };
        if (strong, weak) == self.rumble {
            return Ok(());
        }
        let on = strong != 0 || weak != 0;
        // The controller plays a rumble only while its coils are its own, so the stream is
        // told to step aside first.
        if on && let Some(stream) = &self.stream {
            stream.shared.lock().keep_off = true;
            stream.shared.wake.notify_all();
        }
        let played = if on {
            kernel.play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)
        } else {
            kernel.stop();
            Ok(())
        };
        let own = kernel.id();
        if let Some(stream) = &self.stream {
            let mut state = stream.shared.lock();
            state.own = own;
            state.keep_off = on && played.is_ok();
        }
        played?;
        self.rumble = (strong, weak);
        Ok(())
    }

    /// Write down what the stream said to the controller.
    fn record_stream(&mut self) {
        let Some(stream) = &self.stream else {
            return;
        };
        let said = std::mem::take(&mut stream.shared.lock().said);
        for (name, bytes) in said {
            self.journal.frame(Dir::Tx, name, &bytes, "");
        }
    }

    /// End the stream and make sure the coils are the controller's own again.
    fn end_stream(&mut self) {
        let back = {
            let Some(stream) = self.stream.as_ref() else {
                return;
            };
            stream.shared.close();
            stream.done.recv_timeout(STOP_WAIT).unwrap_or(false)
        };
        self.record_stream();
        if let Some(stream) = self.stream.take() {
            self.last_stream = Some(stream_text(&stream.shared.lock()));
        }
        if !back {
            // The stream did not say that it gave them back, so it is said from here.
            self.say_back();
        }
    }
}

impl Rig for FlydigiRig {
    fn title(&self) -> String {
        self.title.clone()
    }

    fn actuators(&self) -> Vec<Actuator> {
        let mut all = GRIPS.to_vec();
        if self.info.has_trigger_coils() {
            all.extend(TRIGGERS);
        }
        if self.kernel.is_some() {
            all.extend(KERNEL_ACTUATORS);
        }
        all
    }

    fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
        let coils = self.coils();
        let expected = coils + if self.kernel.is_some() { 2 } else { 0 };
        if levels.len() != expected {
            return Err(format!("this controller has {expected} channels, {} were given", levels.len()));
        }
        // A coil takes a waveform; a level means nothing to it.
        match levels[coils..] {
            [strong, weak] => self.set_rumble(strong, weak),
            _ => Ok(()),
        }
    }

    fn renew(&mut self) -> Result<(), String> {
        let (strong, weak) = self.rumble;
        match self.kernel.as_mut() {
            Some(kernel) if strong != 0 || weak != 0 => {
                kernel.play(magnitude(strong), magnitude(weak), KERNEL_EFFECT_MS)
            }
            _ => Ok(()),
        }
    }

    fn stop(&mut self) {
        if self.rumble != (0, 0)
            && let Some(kernel) = self.kernel.as_mut()
        {
            kernel.stop();
        }
        self.rumble = (0, 0);
        self.end_stream();
    }

    fn rest(&mut self) -> Result<String, String> {
        self.stop();
        // The controller passes over a word that it heard a moment ago, so this one waits
        // for its turn.
        if let Some(since) = self.said_back.map(|at| at.elapsed())
            && since < Duration::from_millis(proto::SAME_AGAIN_MS)
        {
            thread::sleep(Duration::from_millis(proto::SAME_AGAIN_MS) - since);
        }
        // Answers that were still on their way are not counted for this word.
        while let Some(report) = self.line.read(Duration::ZERO) {
            self.hear(&report);
        }
        let before = self.switched;
        self.say_back();
        let end = Instant::now() + ANSWER_WAIT;
        while self.switched < before + 2
            && let Some(left) = end.checked_duration_since(Instant::now())
        {
            let Some(report) = self.line.read(left) else {
                break;
            };
            self.hear(&report);
        }
        if self.switched >= before + 2 {
            Ok("its coils follow its own rumble again, and it said so".to_string())
        } else {
            Err("its coils were told to follow its own rumble again, but it did not answer".to_string())
        }
    }

    fn poll(&mut self, budget: Duration) -> Result<(), String> {
        let end = Instant::now() + budget;
        self.record_stream();
        if let Some(why) = self.stream.as_ref().and_then(|stream| stream.shared.lock().ended.clone()) {
            return Err(why);
        }
        if self.stream.is_some() && self.asked_status.elapsed() >= STATUS_EVERY {
            self.ask_status();
        }
        while let Some(left) = end.checked_duration_since(Instant::now()) {
            match self.line.read(left) {
                Some(report) => {
                    self.hear(&report);
                }
                None => break,
            }
        }
        // A channel that is gone answers at once: the rest of the time is still waited out.
        if let Some(left) = end.checked_duration_since(Instant::now()) {
            thread::sleep(left);
        }
        if self.taken && self.stream.is_some() {
            return Err(self.taken_text());
        }
        if self.checked.elapsed() >= Duration::from_secs(1) {
            self.checked = Instant::now();
            if !self.node.exists() {
                return Err(format!("{} is gone", self.node.display()));
            }
        }
        Ok(())
    }

    fn facts(&self) -> Vec<(String, String)> {
        let info = &self.info;
        let by = if info.by_cable { "on a cable" } else { "through its receiver" };
        let power = match info.power {
            Power::Battery => "on battery".to_string(),
            Power::Charging => "charging".to_string(),
            Power::Full => "full".to_string(),
            Power::Other(state) => format!("state {state}"),
        };
        let mut facts = vec![
            ("Reached through".to_string(), format!("a stream of samples over {}", self.node.display())),
            (
                "Controller".to_string(),
                format!("model {}, firmware {}, {by}", info.model, info.firmware_text()),
            ),
            ("Battery".to_string(), format!("{} of 10, {power}", info.battery)),
            (
                "Coils".to_string(),
                if info.has_trigger_coils() {
                    "both grips, and one waveform that both triggers share".to_string()
                } else {
                    "both grips; the triggers have none".to_string()
                },
            ),
            (
                "A game".to_string(),
                format!(
                    "has the coils from the moment it rumbles until {} s after: the controller plays no \
                     rumble while they follow the stream",
                    GAME_KEEPS.as_secs()
                ),
            ),
            ("Support".to_string(), "experimental".to_string()),
        ];
        if info.battery <= 1 && info.power == Power::Battery {
            facts.push((
                "Note".to_string(),
                "the controller switches its motors off when its battery is below a fifth".to_string(),
            ));
        }
        let stream = self
            .stream
            .as_ref()
            .map(|stream| stream_text(&stream.shared.lock()))
            .or(self.last_stream.clone());
        if let Some(text) = stream {
            facts.push(("Stream".to_string(), text));
        }
        match self.refused {
            Some(reason) => facts.push((
                "Controller answered".to_string(),
                format!("{} switches taken; it refused one, reason {reason}", self.switched),
            )),
            None if self.switched > 0 => {
                facts.push(("Controller answered".to_string(), format!("{} switches taken", self.switched)))
            }
            None => {}
        }
        facts
    }

    fn sensors(&self) -> Option<Sensors> {
        let [left, right] = self.reads.as_ref()?.triggers()?;
        Some(Sensors { axes: vec![(TRIGGER_AXES[0], left), (TRIGGER_AXES[1], right)], buttons: Vec::new() })
    }

    fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
        self.end_stream();
        if self.taken {
            return Err(self.taken_text());
        }
        let wire = self.parts.wire()?;
        let watch = self.parts.watch()?;
        let shared = Arc::new(Shared::new());
        {
            let mut state = shared.lock();
            state.keep_off = self.rumble != (0, 0);
            state.own = self.kernel.as_ref().and_then(|kernel| kernel.id());
        }
        let (says_done, done) = mpsc::channel();
        let sender =
            Sender::new(wire, watch, Arc::clone(&shared), self.info.has_trigger_coils(), Instant::now());
        thread::Builder::new()
            .name("flydigi-stream".into())
            .spawn(move || sender.run(says_done))
            .map_err(|e| format!("cannot start the stream: {e}"))?;
        self.stream = Some(Stream { shared: Arc::clone(&shared), done });
        Ok(Some(Box::new(Waves { shared, thinner: Thinner::new(), lanes: self.coils(), made: Vec::new() })))
    }

    fn presses(&mut self) -> Result<Pressed, String> {
        presses_of(self.input.as_deref().ok_or("its buttons cannot be seen")?)
    }

    fn game(&mut self, now: Instant) -> Option<[bool; 4]> {
        let own = self.kernel.as_ref().and_then(|kernel| kernel.id());
        let rumbles = self.watch.as_mut()?.driven(own, now).ok()?;
        let kept = self.stream.as_ref().is_some_and(|stream| stream.shared.lock().game);
        // While a game has the coils it has all of them: the stream is off as a whole.
        Some([rumbles || kept; 4])
    }
}

impl Drop for FlydigiRig {
    fn drop(&mut self) {
        // Whatever the way out was: the coils are not left on a stream that has ended.
        self.end_stream();
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use hid_topology::{HidrawInfo, report_lengths};

    use super::*;
    use crate::discover::HidId;

    /// The reports a fake controller was given, as it sees them, and whether it is gone.
    #[derive(Default)]
    struct Wrote {
        frames: Vec<Vec<u8>>,
        gone: bool,
    }
    type Log = Arc<Mutex<Wrote>>;

    struct FakeWire(Log);
    impl Wire for FakeWire {
        fn write(&mut self, frame: &Cleared) -> io::Result<()> {
            let mut wrote = self.0.lock().unwrap();
            if wrote.gone {
                return Err(io::Error::other("unplugged"));
            }
            wrote.frames.push(frame.body().to_vec());
            Ok(())
        }
    }

    struct FakeWatch(Arc<Mutex<bool>>);
    impl Watching for FakeWatch {
        fn driven(&mut self, _own: Option<u16>, _now: Instant) -> Result<bool, String> {
            Ok(*self.0.lock().unwrap())
        }
    }

    fn body(frame: Cleared) -> Vec<u8> {
        frame.body().to_vec()
    }

    fn to_stream(triggers: bool) -> Vec<Vec<u8>> {
        let first = if triggers { Follow::Stream } else { Follow::Stored };
        vec![body(follow(Coils::Triggers, first)), body(follow(Coils::Grips, Follow::Stream))]
    }

    fn to_controller() -> Vec<Vec<u8>> {
        vec![body(follow(Coils::Triggers, Follow::Stored)), body(follow(Coils::Grips, Follow::Stored))]
    }

    /// A stream with a clock that only moves when the test says so.
    struct Bench {
        sender: Sender,
        shared: Arc<Shared>,
        wrote: Log,
        game: Arc<Mutex<bool>>,
        now: Instant,
        /// How many instants the test has made so far.
        made: usize,
    }

    impl Bench {
        fn new(triggers: bool) -> Bench {
            let shared = Arc::new(Shared::new());
            let wrote = Log::default();
            let game = Arc::new(Mutex::new(false));
            let now = Instant::now();
            let sender = Sender::new(
                Box::new(FakeWire(Arc::clone(&wrote))),
                Box::new(FakeWatch(Arc::clone(&game))),
                Arc::clone(&shared),
                triggers,
                now,
            );
            Bench { sender, shared, wrote, game, now, made: 0 }
        }

        /// The instant with this number: every one is told apart by what its left grip is
        /// given.
        fn instant(number: usize) -> Instants {
            let value = 0.1 + 0.8 * (number % 100) as f32 / 100.0;
            [0.5, value, -value]
        }

        /// One piece of `count` instants of sound arrives.
        fn sound(&mut self, count: usize) {
            let piece: Vec<Instants> = (self.made..self.made + count).map(Bench::instant).collect();
            self.made += count;
            self.shared.lock().take_in(&piece);
        }

        /// One piece of `count` instants in which nothing moves.
        fn silence(&mut self, count: usize) {
            self.shared.lock().take_in(&vec![[0.0; 3]; count]);
        }

        /// Let `length` pass, doing what the stream does in that time.
        fn pass(&mut self, length: Duration) -> Wait {
            let end = self.now + length;
            loop {
                match self.sender.step(self.now) {
                    Wait::Until(when) if when <= end => self.now = self.now.max(when),
                    last => {
                        self.now = end;
                        return last;
                    }
                }
            }
        }

        /// Sound arrives in pieces of 16 instants for `length`, as fast as it is played.
        fn play(&mut self, length: Duration) {
            let pieces = length.as_millis() as usize / 16;
            for _ in 0..pieces {
                self.sound(16);
                self.pass(Duration::from_millis(16));
            }
        }

        fn frames(&self) -> Vec<Vec<u8>> {
            self.wrote.lock().unwrap().frames.clone()
        }

        fn tally(&self) -> Tally {
            self.shared.lock().tally
        }
    }

    fn is_wave(frame: &[u8]) -> bool {
        frame[2] == 0x57
    }

    /// The left grip's part of a stream report.
    fn left_of(frame: &[u8]) -> Vec<u8> {
        (0..INSTANTS).map(|at| frame[5 + 3 * at + 1]).collect()
    }

    #[test]
    fn nothing_is_said_while_there_is_nothing_to_play() {
        let mut bench = Bench::new(true);
        assert_eq!(bench.pass(Duration::from_secs(1)), Wait::ForSound(IDLE_LOOK));
        // Silence that arrives is nothing to play either.
        for _ in 0..50 {
            bench.silence(21);
            assert_eq!(bench.pass(Duration::from_millis(21)), Wait::ForSound(IDLE_LOOK));
        }
        assert!(bench.frames().is_empty());
        assert_eq!(bench.shared.lock().waiting.len(), 0, "and it does not pile up");
    }

    #[test]
    fn the_first_sound_switches_the_coils_over_and_the_stream_waits_for_them() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        let started = bench.now;
        assert_eq!(bench.sender.step(bench.now), Wait::Until(started + SETTLE));
        assert_eq!(bench.frames(), to_stream(true), "the triggers first, then the grips");
        bench.play(Duration::from_millis(80));
        assert_eq!(bench.frames().len(), 2, "nothing more until the switch has settled");
        bench.play(Duration::from_millis(48));
        assert!(bench.frames().len() > 2);
        assert!(bench.frames()[2..].iter().all(|frame| is_wave(frame)));
        assert_eq!(bench.tally().to_stream, 1);
    }

    #[test]
    fn reports_go_out_eight_milliseconds_apart_with_the_instants_in_order() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        // Until the switch has settled, 96 ms of sound arrive in pieces of 16.
        bench.play(Duration::from_millis(96));
        let before = bench.frames().len();
        // What waited longer than needed was left out: the first report starts with the
        // instant that is `start_at` before the newest.
        let start_at = bench.shared.lock().start_at();
        assert_eq!(start_at, 16 + INSTANTS + IN_HAND);
        let reports: Vec<Vec<u8>> = bench.frames()[2..].to_vec();
        assert!(!reports.is_empty());
        let mut counts = Vec::new();
        for _ in 0..10 {
            bench.sound(16);
            bench.pass(Duration::from_millis(16));
            counts.push(bench.frames().len());
        }
        assert!(counts.windows(2).all(|pair| pair[1] - pair[0] == 2), "two reports in 16 ms: {counts:?}");
        // Every report carries the eight instants after those of the one before it.
        let all: Vec<u8> = bench.frames()[2..].iter().flat_map(|frame| left_of(frame)).collect();
        let first = (0..bench.made)
            .find(|&number| {
                let expected = wave(&[[Bench::instant(number)[1], 0.0]; INSTANTS], None);
                left_of(expected.body())[0] == all[0]
            })
            .unwrap();
        for (at, value) in all.iter().enumerate() {
            let expected = wave(&[[Bench::instant(first + at)[1], 0.0]; INSTANTS], None);
            assert_eq!(*value, left_of(expected.body())[0], "instant {at} after the first");
        }
        assert_eq!(bench.tally().filled_in, 0, "no gap was filled in");
        assert!(before > 2);
    }

    #[test]
    fn silence_that_is_played_is_not_streamed() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        let with_sound = bench.frames().len();
        for _ in 0..60 {
            bench.silence(16);
            bench.pass(Duration::from_millis(16));
        }
        let frames = bench.frames();
        let after: Vec<&Vec<u8>> = frames[with_sound..].iter().collect();
        let rest = body(wave(&[[0.0; 2]; INSTANTS], Some(&[0.0; INSTANTS])));
        let moving = after.iter().filter(|frame| ***frame != rest).count();
        let resting = after.iter().filter(|frame| ***frame == rest).count();
        assert!(moving <= 4, "what was still waiting is played out: {moving}");
        assert_eq!(resting, usize::from(RESTS_AFTER), "then the coils are brought to rest, and that is all");
    }

    #[test]
    fn a_game_that_rumbles_gets_the_coils_back_at_once_and_keeps_them() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        let before = bench.frames().len();
        *bench.game.lock().unwrap() = true;
        assert_eq!(bench.sender.step(bench.now), Wait::Until(bench.now + GAME_LOOK));
        let frames = bench.frames();
        assert_eq!(frames.len(), before + 3);
        assert!(is_wave(&frames[before]) && frames[before][5..29].iter().all(|s| *s == 128), "first to rest");
        assert_eq!(frames[before + 1..], to_controller());
        assert!(bench.shared.lock().game);

        // While the game has them, sound is neither played nor kept for later.
        bench.play(Duration::from_millis(400));
        assert_eq!(bench.frames().len(), before + 3);
        assert_eq!(bench.shared.lock().waiting.len(), 0);
        assert!(bench.tally().left_out >= 400);

        // And it keeps them for a while after its last rumble.
        *bench.game.lock().unwrap() = false;
        bench.play(GAME_KEEPS - Duration::from_millis(100));
        assert_eq!(bench.frames().len(), before + 3, "still the game's");
        bench.play(Duration::from_millis(400));
        let frames = bench.frames();
        assert_eq!(frames[before + 3..before + 5], to_stream(true));
        assert!(frames[before + 5..].iter().all(|frame| is_wave(frame)));
        assert!(!bench.shared.lock().game);
        assert_eq!((bench.tally().to_stream, bench.tally().to_controller), (2, 1));
    }

    #[test]
    fn a_stream_that_is_closed_gives_the_coils_back_and_ends() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        bench.shared.close();
        assert_eq!(bench.sender.step(bench.now), Wait::Done);
        let frames = bench.frames();
        assert_eq!(frames[frames.len() - 2..], to_controller());
        assert!(bench.sender.back && !bench.sender.streams);

        // One that never had the coils says nothing at all.
        let mut idle = Bench::new(true);
        idle.shared.close();
        assert_eq!(idle.sender.step(idle.now), Wait::Done);
        assert!(idle.frames().is_empty());
        assert!(idle.sender.back);
    }

    #[test]
    fn without_coils_in_the_triggers_they_stay_with_the_controller() {
        let mut bench = Bench::new(false);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        assert_eq!(bench.frames(), to_stream(false));
        bench.play(Duration::from_millis(200));
        let frames = bench.frames();
        let reports: Vec<&Vec<u8>> = frames[2..].iter().collect();
        assert!(!reports.is_empty());
        for report in reports {
            assert_eq!(report[4], 0x98, "grips only");
            assert!((0..INSTANTS).all(|at| report[5 + 3 * at] == 128), "the trigger column rests");
        }
    }

    #[test]
    fn after_ten_seconds_of_nothing_the_coils_go_back() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        bench.pass(IDLE_BACK - Duration::from_millis(500));
        assert!(bench.sender.streams, "not yet");
        bench.pass(Duration::from_secs(1));
        let frames = bench.frames();
        assert_eq!(frames[frames.len() - 2..], to_controller());
        assert!(!bench.sender.streams);
        // The next sound switches them over again.
        let before = frames.len();
        bench.sound(16);
        bench.pass(Duration::ZERO);
        assert_eq!(bench.frames()[before..], to_stream(true));
    }

    #[test]
    fn after_a_pause_the_switch_is_said_again_before_the_next_sound() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        bench.pass(SAY_AGAIN_AFTER + Duration::from_millis(500));
        let before = bench.frames().len();
        bench.play(Duration::from_millis(64));
        let frames = bench.frames();
        assert_eq!(frames[before..before + 2], to_stream(true), "a controller that slept has forgotten it");
        assert!(
            is_wave(&frames[before + 2]) && frames.len() > before + 3,
            "and the sound does not wait for it"
        );
        assert_eq!(bench.tally().to_stream, 1, "the coils were never given back in between");

        // A short pause needs no second word.
        bench.pass(Duration::from_millis(500));
        let before = bench.frames().len();
        bench.play(Duration::from_millis(64));
        assert!(bench.frames()[before..].iter().all(|frame| is_wave(frame)));
    }

    #[test]
    fn a_controller_that_slept_is_told_again_what_its_coils_follow() {
        let mut bench = rig(0x9f);
        bench.rig.start().unwrap();
        let _waves = bench.rig.wave().unwrap().unwrap();
        let shared = Arc::clone(&bench.rig.stream.as_ref().unwrap().shared);
        let ask = |bench: &mut RigBench| {
            bench.rig.asked_status = Instant::now() - STATUS_EVERY;
            bench.rig.poll(Duration::from_millis(1)).unwrap();
        };
        ask(&mut bench);
        assert!(!shared.lock().forgot, "it answered every time");
        // It sleeps: questions go out and nothing comes back.
        struct Silent(Shown);
        impl Line for Silent {
            fn write(&mut self, frame: &Cleared) -> io::Result<()> {
                self.0.borrow_mut().wrote.push(frame.body().to_vec());
                Ok(())
            }
            fn read(&mut self, _timeout: Duration) -> Option<Vec<u8>> {
                None
            }
        }
        let awake = std::mem::replace(&mut bench.rig.line, Box::new(Silent(Rc::clone(&bench.pad))));
        ask(&mut bench);
        ask(&mut bench);
        assert!(!shared.lock().forgot);
        // It wakes up and answers again.
        bench.rig.line = awake;
        ask(&mut bench);
        assert!(shared.lock().forgot);
        assert_eq!(bench.rig.unanswered, 0);
    }

    #[test]
    fn the_stream_says_the_switch_again_when_the_controller_forgot_it() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        let before = bench.frames().len();
        bench.shared.lock().forgot = true;
        bench.play(Duration::from_millis(32));
        let frames = bench.frames();
        assert_eq!(frames[before..before + 2], to_stream(true));
        assert!(frames[before + 2..].iter().all(|frame| is_wave(frame)) && frames.len() > before + 2);
        assert!(!bench.shared.lock().forgot, "once");
    }

    #[test]
    fn reports_that_were_missed_are_not_sent_in_a_row() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        // The program is held up for a second while sound keeps arriving.
        for _ in 0..60 {
            bench.sound(16);
        }
        bench.now += Duration::from_secs(1);
        let before = bench.frames().len();
        bench.pass(Duration::ZERO);
        assert!(bench.frames().len() - before <= 1, "{} at once", bench.frames().len() - before);
        // From there on it is one every eight milliseconds again.
        bench.pass(Duration::from_millis(16));
        assert_eq!(bench.frames().len() - before, 3);
    }

    #[test]
    fn a_write_that_fails_ends_the_stream() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        bench.wrote.lock().unwrap().gone = true;
        bench.sound(16);
        assert_eq!(bench.pass(Duration::from_millis(16)), Wait::Done);
        assert!(bench.shared.lock().ended.as_deref().is_some_and(|why| why.contains("unplugged")));

        // The coils are still on the stream then. Its last act is to give them back, and
        // when the controller is there again it can say that it did.
        assert!(bench.sender.streams);
        assert!(!bench.sender.finish(), "a controller that is gone hears nothing");
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.wrote.lock().unwrap().gone = true;
        bench.sound(16);
        assert_eq!(bench.pass(Duration::from_millis(100)), Wait::Done);
        bench.wrote.lock().unwrap().gone = false;
        assert!(bench.sender.finish());
        let frames = bench.frames();
        assert_eq!(frames[frames.len() - 2..], to_controller());
        // Once is enough.
        assert!(bench.sender.finish());
        assert_eq!(bench.frames().len(), frames.len());

        // And so does a controller that is gone before the first word.
        let mut bench = Bench::new(true);
        bench.wrote.lock().unwrap().gone = true;
        bench.sound(16);
        assert_eq!(bench.sender.step(bench.now), Wait::Done);
    }

    #[test]
    fn this_programs_own_rumble_keeps_the_stream_off() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        bench.shared.lock().keep_off = true;
        bench.pass(Duration::ZERO);
        let frames = bench.frames();
        assert_eq!(frames[frames.len() - 2..], to_controller());
        let before = frames.len();
        bench.play(Duration::from_millis(200));
        assert_eq!(bench.frames().len(), before);
        bench.shared.lock().keep_off = false;
        bench.sound(16);
        bench.pass(Duration::ZERO);
        assert_eq!(bench.frames()[before..], to_stream(true));
    }

    #[test]
    fn the_pieces_of_sound_decide_how_much_waits_before_the_first_report() {
        let shared = Shared::new();
        let mut state = shared.lock();
        assert_eq!(state.start_at(), 2 * INSTANTS, "never less than two reports");
        state.take_in(&[[0.5; 3]; 5]);
        assert_eq!(state.start_at(), 16);
        state.take_in(&[[0.5; 3]; 21]);
        assert_eq!(state.start_at(), 21 + INSTANTS + IN_HAND);
        state.take_in(&vec![[0.5; 3]; 200]);
        assert_eq!(state.start_at(), START_AT_MOST, "and never more than this");
        // Small pieces again: the large one is forgotten after a while.
        for _ in 0..PIECES {
            state.take_in(&[[0.5; 3]; 5]);
        }
        assert_eq!(state.start_at(), 16);
    }

    #[test]
    fn what_waits_is_never_more_than_would_be_late() {
        let shared = Shared::new();
        let mut state = shared.lock();
        for _ in 0..100 {
            state.take_in(&[[0.5; 3]; 16]);
        }
        let most = state.most();
        assert_eq!(most, 2 * (16 + INSTANTS + IN_HAND) + INSTANTS);
        assert_eq!(state.waiting.len(), most);
        assert_eq!(state.tally.left_out as usize, 1_600 - most);
    }

    #[test]
    fn a_stream_that_is_dropped_with_the_coils_still_on_it_gives_them_back() {
        let mut bench = Bench::new(true);
        bench.sound(16);
        bench.pass(Duration::ZERO);
        bench.play(Duration::from_millis(200));
        let wrote = Arc::clone(&bench.wrote);
        drop(bench);
        let frames = wrote.lock().unwrap().frames.clone();
        assert_eq!(frames[frames.len() - 2..], to_controller());
    }

    #[test]
    fn everything_that_is_ever_written_is_one_of_six_reports() {
        let mut bench = Bench::new(true);
        for round in 0..6 {
            bench.sound(16);
            bench.pass(Duration::ZERO);
            bench.play(Duration::from_millis(300));
            match round {
                0 => bench.pass(SAY_AGAIN_AFTER * 2),
                1 => {
                    *bench.game.lock().unwrap() = true;
                    bench.pass(Duration::from_millis(100));
                    *bench.game.lock().unwrap() = false;
                    bench.pass(GAME_KEEPS)
                }
                2 => bench.pass(IDLE_BACK * 2),
                3 => {
                    bench.shared.lock().keep_off = true;
                    bench.pass(Duration::from_millis(100));
                    bench.shared.lock().keep_off = false;
                    Wait::Done
                }
                _ => Wait::Done,
            };
        }
        bench.shared.close();
        bench.pass(Duration::ZERO);
        let switches = [to_stream(true), to_controller()].concat();
        for frame in bench.frames() {
            assert_eq!(frame.len(), proto::BODY);
            assert!(
                switches.contains(&frame) || (is_wave(&frame) && matches!(frame[4], 0x9e)),
                "{frame:02x?}"
            );
        }
    }

    #[test]
    fn a_low_waveform_passes_the_thinner_and_a_high_one_does_not() {
        let peak_of = |hz: f32| {
            let mut thinner = Thinner::new();
            let mut peak = 0.0f32;
            for i in 0..WAVE_RATE as usize {
                let sample = (std::f32::consts::TAU * hz * i as f32 / WAVE_RATE as f32).sin();
                if let Some([_, left, _]) = thinner.push([0.0, sample, 0.0])
                    && i > 2 * TAPS
                {
                    peak = peak.max(left.abs());
                }
            }
            peak
        };
        for hz in [30.0, 60.0, 90.0, 180.0] {
            let peak = peak_of(hz);
            assert!((0.93..=1.01).contains(&peak), "{hz} Hz comes out at {peak}");
        }
        // These would come out as 10, 100 and 0 Hz if they were let through.
        for hz in [990.0, 1_100.0, 2_000.0, 5_000.0] {
            let peak = peak_of(hz);
            assert!(peak < 0.02, "{hz} Hz comes out at {peak}");
        }
    }

    #[test]
    fn the_thinner_gives_one_instant_for_every_48_samples_and_keeps_the_lanes_apart() {
        let mut thinner = Thinner::new();
        let mut out = Vec::new();
        for _ in 0..PER_INSTANT * 20 {
            if let Some(instant) = thinner.push([0.25, 1.0, -0.5]) {
                out.push(instant);
            }
        }
        assert_eq!(out.len(), 20);
        let [trigger, left, right] = out[19];
        assert!((trigger - 0.25).abs() < 1e-3 && (left - 1.0).abs() < 1e-3 && (right + 0.5).abs() < 1e-3);
        // What is not a number does not get stuck in the filter.
        assert!(thinner.push([f32::NAN, f32::INFINITY, 0.0]).is_none());
        for _ in 0..PER_INSTANT * 10 {
            if let Some(instant) = thinner.push([0.0; 3]) {
                assert!(instant.iter().all(|sample| sample.is_finite()));
            }
        }
    }

    #[test]
    fn waveforms_for_two_triggers_are_added_into_the_one_the_controller_takes() {
        let shared = Arc::new(Shared::new());
        let mut waves =
            Waves { shared: Arc::clone(&shared), thinner: Thinner::new(), lanes: 4, made: Vec::new() };
        // Left grip, right grip, left trigger, right trigger.
        let piece: Vec<f32> = (0..PER_INSTANT * 30).flat_map(|_| [0.5, -0.25, 0.25, 0.5]).collect();
        waves.write(&piece);
        let state = shared.lock();
        assert_eq!(state.waiting.len(), 30);
        let [trigger, left, right] = state.waiting[29];
        assert!((trigger - 0.75).abs() < 1e-3 && (left - 0.5).abs() < 1e-3 && (right + 0.25).abs() < 1e-3);
        drop(state);

        // With coils in the grips only there are two waveforms.
        let shared = Arc::new(Shared::new());
        let mut waves =
            Waves { shared: Arc::clone(&shared), thinner: Thinner::new(), lanes: 2, made: Vec::new() };
        waves.write(&(0..PER_INSTANT * 30).flat_map(|_| [0.5, -0.25]).collect::<Vec<f32>>());
        let [trigger, left, right] = shared.lock().waiting[29];
        assert!(trigger == 0.0 && (left - 0.5).abs() < 1e-3 && (right + 0.25).abs() < 1e-3);
        // Letting go of the waveforms closes the stream.
        drop(waves);
        assert!(shared.lock().closed);
    }

    // The rig.

    /// What a fake controller is: what it says when asked, and what it was told.
    #[derive(Default)]
    struct Pad6 {
        wrote: Vec<Vec<u8>>,
        answers: VecDeque<Vec<u8>>,
        info: Option<Vec<u8>>,
        taken: bool,
        kernel: (u16, u16),
    }
    type Shown = Rc<RefCell<Pad6>>;

    fn reply(head: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut report = head.to_vec();
        report.extend_from_slice(payload);
        report.resize(proto::BODY, 0);
        report[31] = report[2..31].iter().fold(0u8, |sum, byte| sum.wrapping_add(*byte));
        report
    }

    /// What an Apex 6 Pro answered on a cable, with `has` in the place of what it has.
    fn info_reply(has: u8) -> Vec<u8> {
        let mut payload = vec![0u8; 25];
        payload[0] = 150;
        payload[6] = 0x17;
        payload[10] = 0x90;
        payload[11] = 0x68;
        payload[24] = has;
        reply(&[0x5a, 0xa5, 0x01, 0x01, 0x00], &payload)
    }

    struct FakeLine(Shown);
    impl Line for FakeLine {
        fn write(&mut self, frame: &Cleared) -> io::Result<()> {
            let mut pad = self.0.borrow_mut();
            let body = frame.body().to_vec();
            if body == ask_info().body() {
                // Something it reports unasked comes first.
                pad.answers.push_back(reply(&[0x5a, 0xa5, 0xef, 0x01, 0x00], &[1, 2, 3]));
                if let Some(info) = pad.info.clone() {
                    pad.answers.push_back(info);
                }
            } else if body == ask_status().body() {
                let taken = u8::from(pad.taken);
                pad.answers.push_back(reply(&[0x5a, 0xa5, 0x10, 0x01, 0x00], &[taken, 0, 0, 0, taken]));
            } else if body[2] == 0x53 {
                pad.answers.push_back(reply(&[0x5a, 0xa5, 0x53, 0x01, 0x00], &[]));
            }
            pad.wrote.push(body);
            Ok(())
        }

        fn read(&mut self, _timeout: Duration) -> Option<Vec<u8>> {
            self.0.borrow_mut().answers.pop_front()
        }
    }

    struct FakeRumble(Shown);
    impl KnownRumble for FakeRumble {
        fn play(&mut self, strong: u16, weak: u16, _ms: u16) -> Result<(), String> {
            self.0.borrow_mut().kernel = (strong, weak);
            Ok(())
        }
        fn stop(&mut self) {
            self.0.borrow_mut().kernel = (0, 0);
        }
        fn id(&self) -> Option<u16> {
            Some(3)
        }
    }

    /// The parts of a stream that is watched from the test.
    struct FakeParts {
        wrote: Log,
        game: Arc<Mutex<bool>>,
    }
    impl Parts for FakeParts {
        fn wire(&mut self) -> Result<Box<dyn Wire>, String> {
            Ok(Box::new(FakeWire(Arc::clone(&self.wrote))))
        }
        fn watch(&mut self) -> Result<Box<dyn Watching + Send>, String> {
            Ok(Box::new(FakeWatch(Arc::clone(&self.game))))
        }
    }

    struct RigBench {
        rig: FlydigiRig,
        pad: Shown,
        stream: Log,
    }

    fn rig(has: u8) -> RigBench {
        let pad = Shown::default();
        pad.borrow_mut().info = Some(info_reply(has));
        let stream = Log::default();
        let mut line = FakeLine(Rc::clone(&pad));
        let info = identify(&mut line, &mut Journal::off()).unwrap();
        let parts = FakeParts { wrote: Arc::clone(&stream), game: Arc::new(Mutex::new(false)) };
        let mut rig = FlydigiRig::new(
            "Fake 6".to_string(),
            PathBuf::from("/dev/null"),
            Box::new(line),
            Journal::off(),
            info,
            Box::new(parts),
        );
        rig.kernel = Some(Box::new(FakeRumble(Rc::clone(&pad))));
        RigBench { rig, pad, stream }
    }

    #[test]
    fn the_controller_is_asked_what_it_is_and_other_reports_are_passed_over() {
        let bench = rig(0x9f);
        assert_eq!(bench.pad.borrow().wrote, [body(ask_info())]);
        assert_eq!(bench.rig.info.model, 150);
        assert_eq!(bench.rig.info.firmware_text(), "9.0.6.8");
        assert!(bench.rig.info.has_grip_coils() && bench.rig.info.has_trigger_coils());

        // One that does not answer is not guessed at.
        let silent = Shown::default();
        let error = identify(&mut FakeLine(Rc::clone(&silent)), &mut Journal::off()).unwrap_err();
        assert!(error.contains("did not say"), "{error}");
        assert_eq!(silent.borrow().wrote.len(), 1, "one question and nothing else");
    }

    #[test]
    fn at_the_start_the_coils_are_given_back_and_the_controller_is_asked_who_uses_it() {
        let mut bench = rig(0x9f);
        bench.pad.borrow_mut().wrote.clear();
        bench.rig.start().unwrap();
        let mut expected = vec![body(ask_status())];
        expected.extend(to_controller());
        assert_eq!(bench.pad.borrow().wrote, expected, "asked first, then given back");
        assert!(!bench.rig.taken);
    }

    #[test]
    fn resting_gives_the_coils_back_and_waits_for_the_controller_to_say_so() {
        let mut bench = rig(0x9f);
        bench.rig.start().unwrap();
        bench.pad.borrow_mut().wrote.clear();
        let said = bench.rig.rest().unwrap();
        assert!(said.contains("said so"), "{said}");
        assert_eq!(bench.pad.borrow().wrote, to_controller());
        // It kept its distance from the same word a moment before.
        assert!(bench.rig.said_back.is_some());

        // One that does not answer is not said to be fine.
        struct Deaf(Shown);
        impl Line for Deaf {
            fn write(&mut self, frame: &Cleared) -> io::Result<()> {
                self.0.borrow_mut().wrote.push(frame.body().to_vec());
                Ok(())
            }
            fn read(&mut self, _timeout: Duration) -> Option<Vec<u8>> {
                None
            }
        }
        bench.rig.line = Box::new(Deaf(Rc::clone(&bench.pad)));
        let error = bench.rig.rest().unwrap_err();
        assert!(error.contains("did not answer"), "{error}");
    }

    #[test]
    fn a_controller_that_another_program_took_over_is_left_alone() {
        let mut bench = rig(0x9f);
        bench.pad.borrow_mut().taken = true;
        bench.pad.borrow_mut().wrote.clear();
        let error = bench.rig.start().unwrap_err();
        assert!(error.contains("taken") && error.contains("left alone"), "{error}");
        assert_eq!(bench.pad.borrow().wrote, [body(ask_status())], "it was asked and told nothing");
        assert!(bench.rig.wave().is_err());
        assert!(bench.stream.lock().unwrap().frames.is_empty(), "no stream was started");

        // One that is taken over later ends the stream that runs.
        let mut bench = rig(0x9f);
        bench.rig.start().unwrap();
        let _waves = bench.rig.wave().unwrap().unwrap();
        bench.pad.borrow_mut().taken = true;
        bench.rig.asked_status = Instant::now() - STATUS_EVERY;
        let error = bench.rig.poll(Duration::from_millis(5)).unwrap_err();
        assert!(error.contains("taken"), "{error}");
    }

    #[test]
    fn its_coils_are_what_it_says_it_has() {
        let bench = rig(0x9f);
        let ids: Vec<&str> = bench.rig.actuators().iter().map(|actuator| actuator.id).collect();
        assert_eq!(
            ids,
            ["left-grip", "right-grip", "left-trigger", "right-trigger", "kernel-strong", "kernel-weak"]
        );
        assert!(bench.rig.actuators()[..4].iter().all(|actuator| actuator.takes == Takes::Waveform));

        // Coils in the grips only.
        let bench = rig(0x8f);
        let ids: Vec<&str> = bench.rig.actuators().iter().map(|actuator| actuator.id).collect();
        assert_eq!(ids, ["left-grip", "right-grip", "kernel-strong", "kernel-weak"]);
        assert_eq!(bench.rig.coils(), 2);
    }

    #[test]
    fn a_model_without_coils_in_its_grips_is_told_nothing() {
        // Coils in the triggers and motors that turn in the grips.
        let mut bench = rig(0x1f);
        bench.pad.borrow_mut().wrote.clear();
        let why = bench.rig.start().unwrap_err();
        assert!(why.contains("no coils in its grips"), "{why}");
        assert!(bench.pad.borrow().wrote.is_empty(), "not a word after the question what it is");
    }

    #[test]
    fn levels_only_reach_the_kernels_rumble() {
        let mut bench = rig(0x9f);
        bench.pad.borrow_mut().wrote.clear();
        bench.rig.apply(&[100, 100, 100, 100, 0, 0]).unwrap();
        assert!(bench.pad.borrow().wrote.is_empty(), "a coil is never told a level");
        bench.rig.apply(&[0, 0, 0, 0, 50, 100]).unwrap();
        assert_eq!(bench.pad.borrow().kernel, (32_768, 65_535));
        bench.rig.stop();
        assert_eq!(bench.pad.borrow().kernel, (0, 0));
        assert!(bench.rig.apply(&[0, 0]).is_err());
    }

    /// A tenth of a second of a waveform in every lane, as the engine hands it over.
    fn tenth(lanes: usize) -> Vec<f32> {
        (0..WAVE_RATE as usize / 10)
            .flat_map(|i| {
                let sample = 0.5 * (std::f32::consts::TAU * 100.0 * i as f32 / WAVE_RATE as f32).sin();
                vec![sample; lanes]
            })
            .collect()
    }

    #[test]
    fn a_stream_runs_beside_the_rig_and_ends_with_it() {
        let mut bench = rig(0x9f);
        bench.rig.start().unwrap();
        let before = bench.pad.borrow().wrote.len();
        let mut waves = bench.rig.wave().unwrap().unwrap();
        // A third of a second of sound, at the speed of sound.
        for _ in 0..16 {
            waves.write(&tenth(4)[..960 * 4]);
            thread::sleep(Duration::from_millis(20));
        }
        bench.rig.poll(Duration::from_millis(5)).unwrap();
        bench.rig.stop();
        let frames = bench.stream.lock().unwrap().frames.clone();
        assert_eq!(frames[..2], to_stream(true));
        assert_eq!(frames[frames.len() - 2..], to_controller());
        let moved =
            frames.iter().filter(|frame| is_wave(frame) && frame[5..29].iter().any(|s| *s != 128)).count();
        assert!(moved >= 10, "{moved} reports moved a coil");
        // The stream gave the coils back itself, so the rig had nothing to add.
        assert_eq!(bench.pad.borrow().wrote.len(), before);
        let facts = bench.rig.facts();
        let stream = facts.iter().find(|(name, _)| name == "Stream").map(|(_, text)| text.clone()).unwrap();
        assert!(stream.contains("switched to the stream 1 times and back 1 times"), "{stream}");
        // Waveforms that still arrive go nowhere.
        waves.write(&tenth(4));
        assert_eq!(bench.stream.lock().unwrap().frames.len(), frames.len());
    }

    #[test]
    fn a_stream_that_does_not_say_it_gave_the_coils_back_is_cleaned_up_after() {
        let mut bench = rig(0x9f);
        let (says_done, done) = mpsc::channel::<bool>();
        drop(says_done);
        bench.rig.stream = Some(Stream { shared: Arc::new(Shared::new()), done });
        bench.pad.borrow_mut().wrote.clear();
        bench.rig.stop();
        assert_eq!(bench.pad.borrow().wrote, to_controller());

        // And one that says it could not.
        let (says_done, done) = mpsc::channel::<bool>();
        says_done.send(false).unwrap();
        bench.rig.stream = Some(Stream { shared: Arc::new(Shared::new()), done });
        bench.pad.borrow_mut().wrote.clear();
        drop(bench.rig);
        assert_eq!(bench.pad.borrow().wrote, to_controller(), "also when the rig is simply dropped");
    }

    #[test]
    fn the_rigs_own_rumble_makes_the_stream_step_aside() {
        let mut bench = rig(0x9f);
        let _waves = bench.rig.wave().unwrap().unwrap();
        let shared = Arc::clone(&bench.rig.stream.as_ref().unwrap().shared);
        bench.rig.apply(&[0, 0, 0, 0, 40, 0]).unwrap();
        assert!(shared.lock().keep_off);
        assert_eq!(shared.lock().own, Some(3));
        bench.rig.apply(&[0, 0, 0, 0, 0, 0]).unwrap();
        assert!(!shared.lock().keep_off);
    }

    #[test]
    fn only_the_vendor_channel_of_this_family_is_recognised() {
        let channel = |vendor: u32, product: u32, own: Vec<TopLevel>| Channel {
            node: PathBuf::from("/dev/hidraw0"),
            id: Some(HidId { bus: 3, vendor, product }),
            info: HidrawInfo {
                hid_dir: PathBuf::new(),
                own,
                usb_device: None,
                siblings: Vec::new(),
                unsettled: 0,
            },
            usable: true,
        };
        let vendor_page = vec![TopLevel { page: 0xffa0, usage: 0x01 }];
        assert!(is_channel(&channel(0x37d7, 0x2502, vendor_page.clone())));
        // Another product of the same maker, another maker, and this controller's other interfaces.
        assert!(!is_channel(&channel(0x37d7, 0x6001, vendor_page.clone())));
        assert!(!is_channel(&channel(0x1234, 0x2502, vendor_page.clone())));
        assert!(!is_channel(&channel(0x37d7, 0x2502, vec![TopLevel { page: 0xffef, usage: 0x01 }])));
        assert!(!is_channel(&channel(0x37d7, 0x2502, vec![TopLevel { page: 1, usage: 6 }])));
        let mut unknown = channel(0x37d7, 0x2502, vendor_page);
        unknown.id = None;
        assert!(!is_channel(&unknown));
    }

    #[test]
    fn a_channel_with_other_reports_is_not_written_to() {
        // What an Apex 6 Pro declares, from the public-domain fixtures of the openflydigi
        // project.
        let declared = [
            0x06, 0xa0, 0xff, 0x09, 0x01, 0xa1, 0x01, 0x09, 0x03, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08,
            0x95, 0x20, 0x81, 0x02, 0x09, 0x05, 0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x20, 0x91,
            0x02, 0xc0,
        ];
        assert!(takes_these_reports(&report_lengths(&declared).unwrap()));
        let mut longer = declared;
        longer[17] = 0x40;
        assert!(!takes_these_reports(&report_lengths(&longer).unwrap()), "64 bytes in");
        let mut longer = declared;
        longer[30] = 0x40;
        assert!(!takes_these_reports(&report_lengths(&longer).unwrap()), "64 bytes out");
        let mut numbered = declared.to_vec();
        numbered.splice(7..7, [0x85, 0x03]);
        assert!(!takes_these_reports(&report_lengths(&numbered).unwrap()), "reports with an id");
        assert!(!takes_these_reports(&Reports::default()));

        // And that is asked before anything else is done with the channel.
        use crate::discover::tests::declaring;
        let id = HidId { bus: 3, vendor: proto::VENDOR, product: proto::APEX_6 };
        let own = vec![TopLevel { page: proto::CHANNEL.0, usage: proto::CHANNEL.1 }];
        let open = |channel: &Channel| {
            let pad = Pad {
                key: PathBuf::new(),
                name: "Pad".to_string(),
                ff: Vec::new(),
                channels: vec![channel.clone()],
            };
            match open_channel(&pad, channel, &Journal::off()) {
                Ok(_) => "opened".to_string(),
                Err(why) => why,
            }
        };
        let (channel, root) = declaring("flydigi-other", id, own.clone(), &longer);
        assert!(open(&channel).contains("does not declare"), "{}", open(&channel));
        std::fs::remove_dir_all(&root).unwrap();
        // With the reports of this protocol it gets on to the next thing it needs.
        let (channel, root) = declaring("flydigi-own", id, own, &declared);
        assert!(open(&channel).contains("cannot be watched"), "{}", open(&channel));
        std::fs::remove_dir_all(&root).unwrap();
    }
}
