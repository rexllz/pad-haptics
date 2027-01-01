//! `pad-haptics listen`: what this computer plays, as vibration on whatever controller is
//! connected.
//!
//! The sound becomes the shared signal once (see `haptic_signal`), and the controller is
//! given as much of it as its motors can show. Nothing here knows a controller by name.

use std::collections::VecDeque;
use std::io::{self, IsTerminal, Read, Write};
use std::process::{Child, Command, ExitCode, Stdio};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use haptic_signal::{
    Answer, Drive, Familiar, FromSound, Heard, Level, Mix, Motor, Place, Strengths, Takes, Touch, Yield,
};

use crate::journal::Journal;
use crate::kinds::Kinds;
use crate::rig::{self, Actuator, KERNEL_ACTUATORS, KERNEL_GROUP, Pressed, Rig, Sensors, WAVE_RATE, WaveOut};
use crate::ward::Ward;
use crate::{Args, nap, stopping, told};

/// The recorder that comes with PipeWire. A fixed program name cannot be avoided: hearing
/// what the system plays takes a PipeWire client, and this is the one PipeWire ships. It is
/// only named here.
const RECORDER: &str = "pw-record";
/// What the recorder's stream is told, in PipeWire's own notation.
///
/// - `stream.capture.sink`: record what the default output plays, not a microphone.
/// - `node.passive`: do not keep the output awake. Nothing arrives while nothing plays, so
///   an idle desktop costs nothing.
const STREAM: &str = "{ stream.capture.sink = true node.passive = true node.name = pad-haptics media.name = \"pad-haptics listen\" }";
/// Samples of sound in a second, asked of the recorder and expected on standard input. A
/// waveform for a coil is made from every sample, so it has the same pace.
const RATE: u32 = WAVE_RATE;
/// Bytes of one stereo sample: two 32-bit floats, left then right.
const SAMPLE_BYTES: usize = 8;

/// How often the motors are told their strength.
const TICK: Duration = Duration::from_millis(50);
/// Sound older than this is not acted on: the motors rest.
const STALE: Duration = Duration::from_millis(300);
/// A drive that does not change is said again this often.
const RENEW: Duration = Duration::from_secs(1);
/// How often a controller is looked for while none is there.
const LOOK: Duration = Duration::from_secs(2);
/// How often the record gets a line.
const REPORT: Duration = Duration::from_secs(10);
/// How often the line on the terminal is drawn again.
const DRAW: Duration = Duration::from_millis(200);
/// A trigger counts as held from this reading, of 255.
const HELD_FROM: u8 = 40;
/// The strongest drive unless told otherwise, in percent, and the bounds of `--max`.
const MOST: u8 = 80;
const MOST_RANGE: std::ops::RangeInclusive<u8> = 10..=100;
/// The bounds of `--gain`, in decibels.
const GAIN_RANGE: std::ops::RangeInclusive<f32> = -40.0..=40.0;
/// The longest `--delay`, in milliseconds. Sound over Bluetooth is heard about this late.
const LONGEST_DELAY_MS: u32 = 500;
/// The names under which `--trace` notes the signal of every place, in the order of
/// [`Place::ALL`].
const SIGNAL_KEYS: [&str; 4] =
    ["signal-left-grip", "signal-right-grip", "signal-left-trigger", "signal-right-trigger"];
/// Below this level a sound is not worth a line of `--trace`: 60 dB under full scale.
const TRACE_FROM: f32 = 0.001;

/// What is heard, shared between the thread that reads the sound and the loop that drives
/// the motors.
struct Hearing {
    /// Brings the sound to one level, however loud the game is set.
    level: Level,
    sound: FromSound,
    strengths: Strengths,
    /// What every sample is multiplied by.
    gain: f32,
    /// The loudest sample since the last look.
    loudest: f32,
    /// How many samples arrived since the last look.
    arrived: u64,
    /// When sound arrived last.
    heard: Option<Instant>,
    /// Why no more sound will come.
    ended: Option<String>,
    /// The bytes of a sample that has not arrived whole.
    rest: Vec<u8>,
    /// Sound that waits its turn, and how many samples wait: the vibration is held back
    /// by as much as the sound is heard late.
    waiting: VecDeque<(f32, f32)>,
    wait: usize,
    /// The waveforms on their way to a controller with coils, while one is there.
    waves: Option<Waves>,
    /// What names the kind of sound, if that is wanted.
    kinds: Option<Kinds>,
}

/// The waveforms for the motors of one controller that follow a waveform.
struct Waves {
    mix: Mix,
    out: Box<dyn WaveOut>,
    /// What was made and not handed on yet.
    made: Vec<f32>,
}

impl Hearing {
    /// `music`: vibrate to music as well.
    fn new(gain_db: f32, delay_ms: u32, music: bool) -> Hearing {
        // Levelling and leaving music out each take a moment of their own, which is part of
        // the delay asked for.
        let (sound, late) = if music {
            (FromSound::new(RATE), Level::ahead(RATE))
        } else {
            (FromSound::without_music(RATE), Level::ahead(RATE) + Familiar::ahead(RATE))
        };
        let wait = (u64::from(delay_ms.min(LONGEST_DELAY_MS)) * u64::from(RATE) / 1000) as usize;
        Hearing {
            level: Level::new(RATE),
            sound,
            strengths: Strengths::new(RATE),
            gain: 10f32.powf(gain_db / 20.0),
            loudest: 0.0,
            arrived: 0,
            heard: None,
            ended: None,
            rest: Vec::new(),
            waiting: VecDeque::new(),
            wait: wait.saturating_sub(late),
            waves: None,
            kinds: None,
        }
    }

    /// Take in a piece of raw sound. A piece may end in the middle of a sample.
    fn feed(&mut self, bytes: &[u8], now: Instant) {
        self.rest.extend_from_slice(bytes);
        let (samples, _) = self.rest.as_chunks::<SAMPLE_BYTES>();
        let whole = samples.len() * SAMPLE_BYTES;
        for &[l0, l1, l2, l3, r0, r1, r2, r3] in samples {
            let (left, right) = (f32::from_ne_bytes([l0, l1, l2, l3]), f32::from_ne_bytes([r0, r1, r2, r3]));
            // How loud it is as it arrives, with what was asked for on top.
            let loud = left.abs().max(right.abs()) * self.gain;
            if loud.is_finite() {
                self.loudest = self.loudest.max(loud);
            }
            // First to the one level, then as much louder or softer as was asked for.
            let (left, right) = self.level.push(left, right);
            if let Some(kinds) = &mut self.kinds {
                kinds.push((left + right) / 2.0);
            }
            let (left, right) = (left * self.gain, right * self.gain);
            let (left, right) = if self.wait == 0 {
                (left, right)
            } else {
                self.waiting.push_back((left, right));
                if self.waiting.len() <= self.wait {
                    continue;
                }
                self.waiting.pop_front().unwrap_or((0.0, 0.0))
            };
            let frame = self.sound.push(left, right);
            self.strengths.push(frame);
            if let Some(waves) = &mut self.waves {
                waves.mix.push(frame, self.strengths.full(), &mut waves.made);
            }
        }
        self.rest.drain(..whole);
        if whole > 0 {
            self.arrived += (whole / SAMPLE_BYTES) as u64;
            self.heard = Some(now);
        }
        if let Some(waves) = &mut self.waves
            && !waves.made.is_empty()
        {
            waves.out.write(&waves.made);
            waves.made.clear();
        }
    }

    /// The strength of every place since the last look, the loudest sample, and how many
    /// seconds of sound arrived. When no sound arrived lately the strengths are nothing,
    /// whatever was heard last.
    fn take(&mut self, now: Instant) -> ([f32; 4], f32, f32) {
        let strengths = self.strengths.take();
        let fresh = self.heard.is_some_and(|at| now.saturating_duration_since(at) < STALE);
        if !fresh {
            // What still waits belongs to a sound that is over. It must not be felt when
            // the next one starts.
            self.waiting.clear();
            self.level.rest();
        }
        if let Some(kinds) = &mut self.kinds {
            let said = kinds.tick(self.sound.shape().filter(|_| fresh));
            self.sound.believe(said);
        }
        let arrived = std::mem::take(&mut self.arrived) as f32 / RATE as f32;
        (if fresh { strengths } else { [0.0; 4] }, std::mem::take(&mut self.loudest), arrived)
    }

    /// How loud the sound was since the last look and how much of it became signal, how
    /// sure it is that music plays, and by how much the sound is turned up to the one level.
    fn heard(&mut self) -> (Heard, f32, f32) {
        (self.sound.heard(), self.sound.music(), self.level.gain())
    }

    /// With something that names the kind of sound: whether there is an effect in the sound
    /// now (1), none (-1) or that is not known (0), whether that is remembered, and what the
    /// model said since the last call.
    fn kind(&mut self) -> Option<(f32, bool, Option<String>)> {
        let kinds = self.kinds.as_mut()?;
        let (said, known) = kinds.now();
        Some((said.map_or(0.0, |effect| if effect { 1.0 } else { -1.0 }), known, kinds.news()))
    }

    /// Start giving waveforms to `out`, for `coils` motors.
    fn attach(&mut self, out: Box<dyn WaveOut>, coils: usize, most: u8) {
        self.waves = Some(Waves { mix: Mix::new(coils, most, RATE), out, made: Vec::new() });
    }

    /// Stop giving waveforms. The output is let go, which ends it.
    fn detach(&mut self) {
        self.waves = None;
    }

    /// What every coil plays of every place from now on.
    fn share(&mut self, shares: &[[f32; 4]]) {
        if let Some(waves) = &mut self.waves {
            waves.mix.set(shares);
        }
    }

    /// How the waveforms went, for the record.
    fn wave_facts(&self) -> Vec<(String, String)> {
        self.waves.as_ref().map_or_else(Vec::new, |waves| waves.out.facts())
    }
}

fn locked(hearing: &Mutex<Hearing>) -> MutexGuard<'_, Hearing> {
    hearing.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Read sound from `source` until it ends. `paced` holds a source that is faster than real
/// time, a file for one, to the speed of sound.
fn hear(mut source: impl Read + Send + 'static, hearing: Arc<Mutex<Hearing>>, paced: bool) {
    thread::spawn(move || {
        let mut piece = [0u8; 8 * 1024];
        let started = Instant::now();
        let mut bytes: u64 = 0;
        let why = loop {
            match source.read(&mut piece) {
                Ok(0) => break "the sound ended".to_string(),
                Ok(n) => {
                    locked(&hearing).feed(&piece[..n], Instant::now());
                    bytes += n as u64;
                    if paced {
                        let due =
                            Duration::from_secs_f64(bytes as f64 / (SAMPLE_BYTES as f64 * f64::from(RATE)));
                        thread::sleep(due.saturating_sub(started.elapsed()));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => break format!("reading the sound failed: {e}"),
            }
        };
        locked(&hearing).ended = Some(why);
    });
}

/// The recorder, ended when this goes away.
struct Recorder(Child);

impl Recorder {
    fn start(hearing: &Arc<Mutex<Hearing>>) -> Result<Recorder, String> {
        let mut child = Command::new(RECORDER)
            .args(["--raw", "--format", "f32", "--channels", "2", "--rate"])
            .arg(RATE.to_string())
            .args(["-P", STREAM, "-"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| {
                format!("cannot start {RECORDER}: {e}\nIt comes with PipeWire and is what hears the sound.")
            })?;
        let Some(sound) = child.stdout.take() else {
            let _ = child.kill();
            return Err(format!("{RECORDER} gave no output to read"));
        };
        hear(sound, Arc::clone(hearing), false);
        Ok(Recorder(child))
    }
}

impl Drop for Recorder {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Which actuators of a controller are driven: those of one way to reach it, because two
/// ways at once would drive the same motors twice. The way with the most motors shows the
/// most of the signal, so it is taken; `kernel` asks for the two channels every controller
/// has instead.
fn choose(actuators: &[Actuator], kernel: bool) -> Vec<usize> {
    let mut groups: Vec<&str> = Vec::new();
    for actuator in actuators {
        if !groups.contains(&actuator.group) {
            groups.push(actuator.group);
        }
    }
    let size = |group: &str| actuators.iter().filter(|a| a.group == group).count();
    let group = if kernel && groups.contains(&KERNEL_GROUP) {
        Some(KERNEL_GROUP)
    } else {
        // The first of the largest: `max_by_key` takes the last, so look from the back.
        groups.iter().rev().copied().max_by_key(|group| size(group))
    };
    (0..actuators.len()).filter(|&i| Some(actuators[i].group) == group).collect()
}

/// Whether the left and the right trigger are held, when the controller tells.
fn held(sensors: Option<Sensors>) -> Option<[bool; 2]> {
    sensors?.triggers().map(|readings| readings.map(|reading| reading >= HELD_FROM))
}

/// How often the drive changed, the strongest drive of every chosen motor, and for how
/// long a game vibrated the controller itself, over some stretch of time.
#[derive(Debug, Clone, Default)]
struct Tally {
    changes: u64,
    top: Vec<u8>,
    game_seconds: f32,
    /// How often a button or a trigger went down.
    presses: u64,
}

impl Tally {
    fn new(motors: usize) -> Tally {
        Tally { changes: 0, top: vec![0; motors], game_seconds: 0.0, presses: 0 }
    }
}

/// One controller that is being driven from the signal.
struct Session {
    rig: Box<dyn Rig>,
    actuators: Vec<Actuator>,
    /// The positions, among all actuators of the controller, of those that are driven.
    chosen: Vec<usize>,
    drive: Drive,
    /// Which places are left to the sound while a game vibrates the controller itself.
    places: Yield,
    /// Whether the sound gives way to such a game at all.
    gives_way: bool,
    /// What was pressed and how long ago, when the sound has to follow a press.
    presses: Option<(Pressed, Answer)>,
    /// The places that are never filled in from the sound, in the order of [`Place::ALL`].
    left_alone: [bool; 4],
    /// Whether the controller can tell what a game does, and whether it does something now.
    watches: bool,
    game_now: bool,
    /// How many of the chosen motors follow a waveform.
    coils: usize,
    applied: Vec<u8>,
    applied_at: Instant,
    /// What every chosen motor does now, in percent, whatever it takes.
    doing: Vec<u8>,
    /// In the last tick: whether something was pressed, whether something was held or
    /// moved, and how much of the signal the presses left.
    touched: Option<(Touch, f32)>,
    /// Since the last report, and since the start.
    lately: Tally,
    whole: Tally,
}

impl Session {
    /// Take over `rig`. A controller with coils gets its waveforms from `hearing`.
    fn start(
        mut rig: Box<dyn Rig>,
        options: &Options,
        hearing: &Mutex<Hearing>,
        now: Instant,
    ) -> Result<Session, String> {
        let actuators = rig.actuators();
        let chosen = choose(&actuators, options.kernel);
        if chosen.is_empty() {
            return Err(format!("{} has nothing that can vibrate", rig.title()));
        }
        let mut motors = Vec::new();
        for &position in &chosen {
            let actuator = &actuators[position];
            let Some(at) = Place::from_id(actuator.place) else {
                return Err(format!("{} is at a place this program does not know", actuator.id));
            };
            motors.push(Motor { at, carries: actuator.carries, takes: actuator.takes });
        }
        // A press is noticed up to one tick after it happened.
        let delay = Duration::from_millis(options.delay.into()).saturating_sub(TICK).as_secs_f32();
        let presses = match options.presses {
            ByPresses::Not => None,
            ByPresses::Only => Some((rig.presses()?, Answer::new(delay, true))),
            // Without a look at the buttons every sound counts the same.
            ByPresses::Stronger => rig.presses().ok().map(|pressed| (pressed, Answer::new(delay, false))),
        };
        let coils = motors.iter().filter(|motor| motor.takes == Takes::Waveform).count();
        if coils > 0 {
            let Some(out) = rig.wave()? else {
                return Err(format!("{} has coils but no way to give them a waveform", rig.title()));
            };
            locked(hearing).attach(out, coils, options.most);
        }
        Ok(Session {
            rig,
            applied: vec![0; actuators.len()],
            doing: vec![0; chosen.len()],
            touched: None,
            lately: Tally::new(chosen.len()),
            whole: Tally::new(chosen.len()),
            drive: Drive::new(motors, options.most),
            places: Yield::new(),
            gives_way: !options.both,
            presses,
            left_alone: options.left_alone,
            watches: false,
            game_now: false,
            coils,
            actuators,
            chosen,
            applied_at: now,
        })
    }

    /// Why the sound will not give way to a game on this controller, when it will not:
    /// there is no way to tell what a game does with it.
    fn blind(&mut self, now: Instant) -> Option<&'static str> {
        (self.gives_way && self.rig.game(now).is_none()).then_some(BLIND)
    }

    /// Who is driven and how, in one line.
    fn describe(&self) -> String {
        let ids: Vec<&str> = self.chosen.iter().map(|&i| self.actuators[i].id).collect();
        let group = self.chosen.first().map_or("", |&i| self.actuators[i].group);
        format!("{}: {group}: {}", self.rig.title(), ids.join(", "))
    }

    /// One tick: tell the motors what to do, then listen to the controller until `until`.
    /// When anything fails the motors are switched off before the error is returned.
    fn tick(
        &mut self,
        hearing: &Mutex<Hearing>,
        strengths: [f32; 4],
        seconds: f32,
        now: Instant,
        until: Instant,
    ) -> Result<(), String> {
        let outcome = self.advance(hearing, strengths, seconds, now, until);
        if outcome.is_err() {
            self.rest(hearing);
        }
        outcome
    }

    fn advance(
        &mut self,
        hearing: &Mutex<Hearing>,
        strengths: [f32; 4],
        seconds: f32,
        now: Instant,
        until: Instant,
    ) -> Result<(), String> {
        let held = held(self.rig.sensors());
        let game = if self.gives_way { self.rig.game(now) } else { None };
        self.watches = game.is_some();
        self.game_now = game.is_some_and(|places| places.contains(&true));
        if self.game_now {
            self.lately.game_seconds += seconds;
            self.whole.game_seconds += seconds;
        }
        // A place that is left alone is as if a game had it all the time.
        let mut taken = game.unwrap_or([false; 4]);
        for (taken, left_alone) in taken.iter_mut().zip(self.left_alone) {
            *taken |= left_alone;
        }
        let mut share = self.places.step(taken, seconds);
        if let Some((pressed, answer)) = &mut self.presses {
            let touch = pressed().map_err(|e| format!("its buttons cannot be seen any more: {e}"))?;
            let kept = answer.step(touch, seconds);
            share = share.map(|share| share * kept);
            if touch.pressed {
                self.lately.presses += 1;
                self.whole.presses += 1;
            }
            self.touched = Some((touch, kept));
        }
        let wanted = self.drive.step(strengths, share, held, seconds).to_vec();
        // Every actuator that was not chosen stays at nothing, and so does one that takes a
        // waveform: a level would make it play a tone of its own.
        let mut levels = vec![0; self.actuators.len()];
        for (&position, &percent) in self.chosen.iter().zip(&wanted) {
            if self.actuators[position].takes == Takes::Strength {
                levels[position] = percent;
            }
        }
        if self.coils > 0 {
            locked(hearing).share(&self.drive.shares());
        }
        if levels != self.applied {
            self.rig.apply(&levels)?;
            self.applied = levels;
            self.applied_at = now;
            self.lately.changes += 1;
            self.whole.changes += 1;
        } else if levels.iter().any(|&level| level > 0)
            && now.saturating_duration_since(self.applied_at) >= RENEW
        {
            self.rig.renew()?;
            self.applied_at = now;
        }
        for tally in [&mut self.lately, &mut self.whole] {
            for (top, &percent) in tally.top.iter_mut().zip(&wanted) {
                *top = (*top).max(percent);
            }
        }
        self.doing = wanted;
        let budget = until.saturating_duration_since(Instant::now()).max(Duration::from_millis(1));
        self.rig.poll(budget)
    }

    /// Switch the motors off and forget what was sent.
    fn rest(&mut self, hearing: &Mutex<Hearing>) {
        self.rig.stop();
        self.applied.fill(0);
        self.doing.fill(0);
        self.touched = None;
        self.drive.rest();
        if self.coils > 0 {
            locked(hearing).share(&[]);
        }
    }

    /// No more waveforms for this controller. Its motors are off already.
    fn let_go(&mut self, hearing: &Mutex<Hearing>) {
        if self.coils > 0 {
            locked(hearing).detach();
        }
    }

    /// The driven motors and what they do now, as `name percent`.
    fn now(&self) -> String {
        let mut parts: Vec<String> = self
            .chosen
            .iter()
            .zip(&self.doing)
            .map(|(&i, percent)| format!("{} {percent:>3}", self.actuators[i].id))
            .collect();
        if self.game_now {
            parts.push("(the game vibrates)".to_string());
        }
        parts.join("  ")
    }

    fn line(&self, tally: &Tally, hearing: &Mutex<Hearing>) -> String {
        let tops: Vec<String> = self
            .chosen
            .iter()
            .zip(&tally.top)
            .map(|(&i, top)| format!("{} up to {top}", self.actuators[i].id))
            .collect();
        let mut line = format!("{} changes; {}", tally.changes, tops.join(", "));
        if self.presses.is_some() {
            line.push_str(&format!("; presses: {}", tally.presses));
        }
        if self.watches {
            line.push_str(&format!("; the game vibrated for {:.1} s", tally.game_seconds));
        }
        let wave = locked(hearing).wave_facts();
        for (name, value) in self.rig.facts().into_iter().chain(wave) {
            if name == "Vibration commands" || name == "Battery" || name == "Waveform" {
                line.push_str(&format!("; {}: {value}", name.to_lowercase()));
            }
        }
        line
    }

    /// One line of `--trace`: what was heard in this tick, what became of it and what the
    /// motors were told. `None` when nothing was heard, touched or told.
    ///
    /// Levels are in decibels under full scale, the rest in percent or as 0 and 1. Which
    /// button it was is not in it, and no sound can be made from it again.
    fn traced(
        &self,
        loudest: f32,
        (heard, music, boost): (Heard, f32, f32),
        strengths: [f32; 4],
    ) -> Option<Vec<(&'static str, f32)>> {
        let touch = self.touched.map(|(touch, _)| touch);
        let quiet = loudest < TRACE_FROM
            && !touch.is_some_and(|touch| touch.pressed || touch.busy)
            && self.doing.iter().all(|&percent| percent == 0);
        if quiet {
            return None;
        }
        let flag = |on: bool| if on { 1.0 } else { 0.0 };
        let mut line = vec![
            ("loud", level_db(loudest)),
            ("boost", level_db(boost)),
            ("low", level_db(heard.low)),
            ("low-kept", level_db(heard.low_kept)),
            ("high", level_db(heard.high)),
            ("high-kept", level_db(heard.high_kept)),
            ("music", music * 100.0),
            ("noise", heard.noise * 100.0),
            ("texture", level_db(heard.texture)),
            ("beeps", heard.beeps * 100.0),
        ];
        line.extend(SIGNAL_KEYS.into_iter().zip(strengths.map(|strength| strength * 100.0)));
        if let Some((touch, kept)) = self.touched {
            line.extend([
                ("pressed", flag(touch.pressed)),
                ("busy", flag(touch.busy)),
                ("answer", kept * 100.0),
            ]);
        }
        if self.watches {
            line.push(("game", flag(self.game_now)));
        }
        line.extend(
            self.chosen
                .iter()
                .zip(&self.doing)
                .map(|(&i, &percent)| (self.actuators[i].id, f32::from(percent))),
        );
        Some(line)
    }

    /// What happened since the last report, for the record.
    fn report(&mut self, hearing: &Mutex<Hearing>) -> String {
        let line = self.line(&self.lately, hearing);
        self.lately = Tally::new(self.chosen.len());
        line
    }

    /// What happened since the start.
    fn summary(&self, hearing: &Mutex<Hearing>) -> String {
        self.line(&self.whole, hearing)
    }
}

/// A controller that is not there: it prints what it would have been told. It has four
/// motors and the kernel's two, or four coils in the place of the four motors.
struct Dry {
    started: Instant,
    applied: Vec<u8>,
    coils: bool,
}

/// Said once when every tick is noted.
const TRACING: &str = "tracing: twenty times a second the journal gets how loud the sound was, how much of it \
                       became vibration, whether something was pressed and what the motors were told. \
                       Not the sound itself, and not which button. About 15 MB an hour.";

/// Said once when a controller is taken in use and a game's own rumble cannot be watched.
const BLIND: &str =
    "what a game does with this controller cannot be seen, so the sound will not give way to a game";

const DRY_GROUP: &str = "Four motors (not there)";
const DRY_COIL_GROUP: &str = "Four coils (not there)";

const fn dry(id: &'static str, carries: &'static [Place]) -> Actuator {
    Actuator { id, label: id, place: id, group: DRY_GROUP, carries, takes: Takes::Strength }
}

const fn dry_coil(id: &'static str, carries: &'static [Place]) -> Actuator {
    Actuator { id, label: id, place: id, group: DRY_COIL_GROUP, carries, takes: Takes::Waveform }
}

const DRY_ACTUATORS: [Actuator; 4] = [
    dry("left-grip", &[Place::LeftGrip]),
    dry("right-grip", &[Place::RightGrip]),
    dry("left-trigger", &[Place::LeftTrigger]),
    dry("right-trigger", &[Place::RightTrigger]),
];

const DRY_COILS: [Actuator; 4] = [
    dry_coil("left-grip", &[Place::LeftGrip]),
    dry_coil("right-grip", &[Place::RightGrip]),
    dry_coil("left-trigger", &[Place::LeftTrigger]),
    dry_coil("right-trigger", &[Place::RightTrigger]),
];

impl Dry {
    fn new(coils: bool) -> Dry {
        Dry { started: Instant::now(), applied: vec![0; DRY_ACTUATORS.len() + KERNEL_ACTUATORS.len()], coils }
    }
}

impl Rig for Dry {
    fn title(&self) -> String {
        "no controller (dry run)".to_string()
    }

    fn actuators(&self) -> Vec<Actuator> {
        let four = if self.coils { DRY_COILS } else { DRY_ACTUATORS };
        four.into_iter().chain(KERNEL_ACTUATORS).collect()
    }

    fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
        if levels != self.applied {
            let actuators = self.actuators();
            let on: Vec<String> = actuators
                .iter()
                .zip(levels)
                .filter(|(_, level)| **level > 0)
                .map(|(actuator, level)| format!("{} {level}", actuator.id))
                .collect();
            let line = if on.is_empty() { "off".to_string() } else { on.join("  ") };
            println!("{:8.2} s  {line}", self.started.elapsed().as_secs_f64());
            self.applied = levels.to_vec();
        }
        Ok(())
    }

    fn renew(&mut self) -> Result<(), String> {
        Ok(())
    }

    fn stop(&mut self) {
        if self.applied.iter().any(|&level| level > 0) {
            println!("{:8.2} s  off", self.started.elapsed().as_secs_f64());
        }
        self.applied.fill(0);
    }

    fn poll(&mut self, budget: Duration) -> Result<(), String> {
        nap(budget);
        Ok(())
    }

    fn facts(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    fn sensors(&self) -> Option<Sensors> {
        None
    }

    fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
        Ok(self.coils.then(|| {
            Box::new(DryWave::new(DRY_COILS.iter().map(|coil| coil.id).collect())) as Box<dyn WaveOut>
        }))
    }
}

/// Instants in one line of a [`DryWave`]: a twentieth of a second.
const DRY_WINDOW: u64 = RATE as u64 / 20;
/// A coil that moves less than this share of all the way counts as still.
const DRY_STILL: f32 = 0.005;

/// Where the waveforms of a controller that is not there go: it prints how far every coil
/// moved in each twentieth of a second, in percent of all the way.
struct DryWave {
    names: Vec<&'static str>,
    /// The furthest every coil moved in this window.
    furthest: Vec<f32>,
    instants: u64,
    moving: bool,
    /// The furthest any coil moved at all.
    ever: f32,
}

impl DryWave {
    fn new(names: Vec<&'static str>) -> DryWave {
        DryWave { furthest: vec![0.0; names.len()], names, instants: 0, moving: false, ever: 0.0 }
    }

    /// The line for the window that just ended, when there is something to say.
    fn window(&mut self) -> Option<String> {
        let moved: Vec<String> = self
            .names
            .iter()
            .zip(&self.furthest)
            .filter(|(_, furthest)| **furthest >= DRY_STILL)
            .map(|(name, furthest)| format!("{name} {:.0}", furthest * 100.0))
            .collect();
        let was_moving = std::mem::replace(&mut self.moving, !moved.is_empty());
        self.furthest.fill(0.0);
        let seconds = self.instants as f64 / f64::from(RATE);
        match (moved.is_empty(), was_moving) {
            (false, _) => Some(format!("{seconds:8.2} s  wave  {}", moved.join("  "))),
            (true, true) => Some(format!("{seconds:8.2} s  wave  still")),
            (true, false) => None,
        }
    }
}

impl WaveOut for DryWave {
    fn write(&mut self, samples: &[f32]) {
        for instant in samples.chunks_exact(self.names.len().max(1)) {
            for (furthest, sample) in self.furthest.iter_mut().zip(instant) {
                *furthest = furthest.max(sample.abs());
                self.ever = self.ever.max(sample.abs());
            }
            self.instants += 1;
            if self.instants.is_multiple_of(DRY_WINDOW)
                && let Some(line) = self.window()
            {
                println!("{line}");
            }
        }
    }

    fn facts(&self) -> Vec<(String, String)> {
        vec![(
            "Waveform".to_string(),
            format!(
                "{:.1} s made, moving up to {:.0} percent of all the way",
                self.instants as f64 / f64::from(RATE),
                self.ever * 100.0
            ),
        )]
    }
}

/// How the vibration goes by the buttons of the controller.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ByPresses {
    /// A sound after a press is felt in full and others softer.
    Stronger,
    /// A sound that no press came before is not felt.
    Only,
    /// Buttons play no part.
    Not,
}

struct Options {
    wanted: Option<String>,
    most: u8,
    kernel: bool,
    /// Vibrate to music as well.
    music: bool,
    /// What the buttons of the same controller have to do with it.
    presses: ByPresses,
    /// How long the vibration is held back, in milliseconds.
    delay: u32,
    /// Vibrate from the sound even while a game vibrates the controller itself.
    both: bool,
    /// Places the sound never fills in, in the order of [`Place::ALL`].
    left_alone: [bool; 4],
    from_stdin: bool,
    dry: bool,
    /// With `dry`: four coils in the place of the four motors.
    coils: bool,
    seconds: Option<u64>,
    /// A command is run alongside, and the output belongs to it.
    beside: bool,
    /// Note every tick in the journal.
    trace: bool,
    /// Name the kinds of sound with the model, if one is installed.
    kinds: bool,
}

impl Options {
    /// Say something to whoever started this program. Beside a command it goes where
    /// problems go and under this program's name, so the command's own output stays its own.
    fn say(&self, text: &str) {
        if self.beside {
            eprintln!("pad-haptics: {text}");
        } else {
            println!("{text}");
        }
    }
}

/// Read the places named after `--leave`: single places by their id, or both of a kind.
fn places_named(text: &str) -> Result<[bool; 4], String> {
    let mut named = [false; 4];
    for word in text.split(',').map(str::trim) {
        let places: &[Place] = match word {
            "grips" => &[Place::LeftGrip, Place::RightGrip],
            "triggers" => &[Place::LeftTrigger, Place::RightTrigger],
            other => match Place::ALL.iter().find(|place| place.id() == other) {
                Some(place) => std::slice::from_ref(place),
                None => {
                    let ids: Vec<&str> = Place::ALL.iter().map(|place| place.id()).collect();
                    return Err(format!("--leave takes grips, triggers, {}; not {other:?}", ids.join(", ")));
                }
            },
        };
        for place in places {
            named[place.index()] = true;
        }
    }
    Ok(named)
}

/// A level in decibels under full scale, and -99 for silence.
fn level_db(level: f32) -> f32 {
    if level > 0.000_011 { (20.0 * level.log10()).round() } else { -99.0 }
}

fn decibels(level: f32) -> String {
    if level > 0.000_01 { format!("{:>4.0} dB", 20.0 * level.log10()) } else { " silent".to_string() }
}

/// `pad-haptics listen`.
pub fn run(mut args: Args) -> Result<ExitCode, String> {
    let command = args.after_dashes();
    let wanted = args.text("--pad")?;
    let most = args.number::<u8>("--max")?.unwrap_or(MOST);
    let gain = args.number::<f32>("--gain")?.unwrap_or(0.0);
    let delay = args.number::<u32>("--delay")?.unwrap_or(0);
    let left_alone = args.text("--leave")?.map_or(Ok([false; 4]), |text| places_named(&text))?;
    let presses = match (args.flag("--presses"), args.flag("--no-presses")) {
        (true, true) => return Err("--presses and --no-presses exclude each other".to_string()),
        (true, false) => ByPresses::Only,
        (false, true) => ByPresses::Not,
        (false, false) => ByPresses::Stronger,
    };
    let options = Options {
        wanted,
        most,
        kernel: args.flag("--kernel"),
        music: args.flag("--music"),
        presses,
        delay,
        both: args.flag("--both"),
        left_alone,
        from_stdin: args.flag("--stdin"),
        dry: args.flag("--dry-run"),
        coils: args.flag("--coils"),
        seconds: args.number("--seconds")?,
        beside: command.is_some(),
        trace: args.flag("--trace"),
        kinds: !args.flag("--no-kinds"),
    };
    args.finish()?;
    if command.is_some() && (options.seconds.is_some() || options.from_stdin) {
        return Err("a command ends the listening by ending and has the input for itself, \
                    so it goes with neither --seconds nor --stdin"
            .to_string());
    }
    if !MOST_RANGE.contains(&most) {
        return Err(format!("--max is {} to {} percent", MOST_RANGE.start(), MOST_RANGE.end()));
    }
    if !GAIN_RANGE.contains(&gain) {
        return Err(format!("--gain is {} to {} decibels", GAIN_RANGE.start(), GAIN_RANGE.end()));
    }
    if delay > LONGEST_DELAY_MS {
        return Err(format!("--delay is 0 to {LONGEST_DELAY_MS} milliseconds"));
    }
    if options.presses == ByPresses::Only && options.dry {
        return Err("--presses goes by the buttons of a controller, and --dry-run has none".to_string());
    }
    if options.trace && options.dry {
        return Err("--trace goes into the journal, and --dry-run keeps none".to_string());
    }
    if options.coils && !options.dry {
        return Err("--coils shows a controller that is not there, so it needs --dry-run".to_string());
    }

    // The command comes first: whatever goes wrong with the vibration, it runs.
    let mut ward = command.as_deref().map(|command| Ward::start(command, &[])).transpose()?;
    let listened = listen(&options, gain, ward.as_mut());
    let Some(ward) = ward else {
        return listened.map(|()| ExitCode::SUCCESS);
    };
    if let Err(why) = listened {
        options.say(&format!("{why}\nThe command goes on without vibration from its sound."));
    }
    Ok(ward.see_out(told))
}

/// Hear what this computer plays and drive a controller from it, until told to stop or
/// until `ward` has ended.
fn listen(options: &Options, gain: f32, ward: Option<&mut Ward>) -> Result<(), String> {
    let hearing = Arc::new(Mutex::new(Hearing::new(gain, options.delay, options.music)));
    // With music wanted nothing is told apart, so there is nothing to name either.
    let kinds = (options.kinds && !options.music).then(|| Kinds::open(RATE, !options.dry));
    let _recorder = if options.from_stdin {
        hear(io::stdin(), Arc::clone(&hearing), true);
        options.say(&format!("listening to standard input: 32-bit float samples, stereo, {RATE} a second"));
        None
    } else {
        let recorder = Recorder::start(&hearing)?;
        // With `--trace` numbers about the sound are kept, and it says so further down.
        let kept = if options.trace {
            "Nothing is sent anywhere."
        } else if kinds.is_some() {
            "No sound is kept or sent anywhere."
        } else {
            "Nothing is kept or sent anywhere."
        };
        options.say(&if options.beside {
            format!("listening to what this computer plays for as long as the command runs. {kept}")
        } else {
            format!("listening to what this computer plays. {kept} Ctrl+C ends it.")
        });
        Some(recorder)
    };
    if let Some((kinds, told)) = kinds {
        options.say(&told);
        locked(&hearing).kinds = Some(kinds);
    }
    let mut journal = if options.dry { Journal::off() } else { Journal::create("listen") };
    if let Some(path) = journal.path() {
        options.say(&format!("journal: {}", path.display()));
        if options.trace {
            options.say(TRACING);
            journal.note("trace", TRACING);
        }
    }
    let mut open = || -> Result<Box<dyn Rig>, String> {
        if options.dry {
            return Ok(Box::new(Dry::new(options.coils)));
        }
        // The controller's own record stays off: it would grow by a line for every command.
        rig::open(&Journal::off(), options.wanted.as_deref())
    };
    let followed = follow(&hearing, options, &mut journal, &mut open, ward);
    if let Some(Err(why)) = locked(&hearing).kinds.as_mut().map(Kinds::save) {
        options.say(&why);
    }
    followed
}

/// Drive whatever controller `open` finds from what is heard, until told to stop, until the
/// time is up, until the sound ends or until `ward` has ended. The motors are off on every
/// way out.
/// A line of `--trace` with what is believed of the sound at its end: whether an effect is
/// in it (1), none is (-1) or that is not known (0), and whether that is from having heard
/// the sound before. Without a model the line stays as it is.
fn with_kind(mut line: Vec<(&'static str, f32)>, believed: Option<(f32, bool)>) -> Vec<(&'static str, f32)> {
    if let Some((said, known)) = believed {
        line.extend([("effect", said), ("known", if known { 1.0 } else { 0.0 })]);
    }
    line
}

fn follow(
    hearing: &Mutex<Hearing>,
    options: &Options,
    journal: &mut Journal,
    open: &mut dyn FnMut() -> Result<Box<dyn Rig>, String>,
    mut ward: Option<&mut Ward>,
) -> Result<(), String> {
    let started = Instant::now();
    // A line that is drawn over and over would run through the output of a command.
    let draw = !options.dry && !options.beside && io::stdout().is_terminal();
    let mut session: Option<Session> = None;
    let mut looked: Option<Instant> = None;
    let mut missing = String::new();
    let mut last = started;
    let mut reported = started;
    let mut drawn = started;
    let mut loudest_shown: f32 = 0.0;
    let mut loudest_reported: f32 = 0.0;
    let mut arrived_reported: f32 = 0.0;

    let outcome = loop {
        if stopping() || options.seconds.is_some_and(|s| started.elapsed() >= Duration::from_secs(s)) {
            break Ok(());
        }
        if ward.as_mut().is_some_and(|ward| ward.has_ended()) {
            break Ok(());
        }
        let now = Instant::now();
        let seconds = now.duration_since(last).as_secs_f32();
        last = now;
        let (strengths, loudest, arrived, heard, kind, ended) = {
            let mut hearing = locked(hearing);
            let (strengths, loudest, arrived) = hearing.take(now);
            (strengths, loudest, arrived, hearing.heard(), hearing.kind(), hearing.ended.clone())
        };
        // What the model said goes into the record beside the ticks it is about.
        if options.trace
            && let Some((.., Some(said))) = &kind
        {
            journal.note("kind", said);
        }
        if let Some(why) = ended {
            break if options.from_stdin { Ok(()) } else { Err(format!("{RECORDER} stopped: {why}")) };
        }
        loudest_shown = loudest_shown.max(loudest);
        loudest_reported = loudest_reported.max(loudest);
        arrived_reported += arrived;

        if session.is_none() && looked.is_none_or(|at| at.elapsed() >= LOOK) {
            looked = Some(now);
            match open().and_then(|rig| Session::start(rig, options, hearing, now)) {
                Ok(mut found) => {
                    options.say(&format!(
                        "{}controller: {}",
                        if draw { "\r\x1b[K" } else { "" },
                        found.describe()
                    ));
                    journal.note("controller", &found.describe());
                    // A controller that is not there has no game to give way to.
                    if !options.dry
                        && let Some(why) = found.blind(now)
                    {
                        options.say(why);
                        journal.note("blind", why);
                    }
                    missing.clear();
                    session = Some(found);
                }
                Err(why) => {
                    if why != missing {
                        options
                            .say(&format!("{}no controller yet: {why}", if draw { "\r\x1b[K" } else { "" }));
                        journal.note("no-controller", &why);
                        missing = why;
                    }
                }
            }
        }

        match session.as_mut() {
            Some(active) => {
                if let Err(problem) = active.tick(hearing, strengths, seconds, now, now + TICK) {
                    options.say(&format!("{}controller lost: {problem}", if draw { "\r\x1b[K" } else { "" }));
                    journal.note("lost", &problem);
                    active.let_go(hearing);
                    session = None;
                    looked = Some(Instant::now());
                } else if options.trace
                    && let Some(line) = active.traced(loudest, heard, strengths)
                {
                    let believed = kind.map(|(said, known, _)| (said, known));
                    journal.values("tick", &with_kind(line, believed));
                }
            }
            None => nap(TICK),
        }

        if draw && drawn.elapsed() >= DRAW {
            let motors = session.as_ref().map_or("waiting for a controller".to_string(), Session::now);
            print!("\r\x1b[K{motors}   sound {}", decibels(loudest_shown));
            let _ = io::stdout().flush();
            drawn = Instant::now();
            loudest_shown = 0.0;
        }
        if reported.elapsed() >= REPORT {
            let motors =
                session.as_mut().map_or("no controller".to_string(), |active| active.report(hearing));
            let music = match locked(hearing).sound.music() {
                sure if sure > 0.0 => format!(", music left out {:.0} %", sure * 100.0),
                _ => String::new(),
            };
            let sound = format!(
                "{arrived_reported:.1} s of sound, up to {}{music}",
                decibels(loudest_reported).trim()
            );
            journal.note("report", &format!("{sound}; {motors}"));
            reported = Instant::now();
            loudest_reported = 0.0;
            arrived_reported = 0.0;
        }
    };

    if let Some(active) = session.as_mut() {
        active.rest(hearing);
        let line = active.summary(hearing);
        active.let_go(hearing);
        journal.note("end", &line);
        options.say(&format!(
            "{}after {:.0} s: {line}",
            if draw { "\r\x1b[K" } else { "" },
            started.elapsed().as_secs_f64()
        ));
    } else if draw {
        println!();
    }
    outcome
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::f32::consts::TAU;
    use std::rc::Rc;

    use super::*;

    const GROUP: &str = "four";

    const fn motor(id: &'static str, carries: &'static [Place]) -> Actuator {
        Actuator { id, label: id, place: id, group: GROUP, carries, takes: Takes::Strength }
    }

    const fn coil(id: &'static str, place: &'static str, carries: &'static [Place]) -> Actuator {
        Actuator { id, label: id, place, group: GROUP, carries, takes: Takes::Waveform }
    }

    /// Two coils in the grips that also play the part of the triggers, and nothing else.
    fn two_coils() -> Vec<Actuator> {
        vec![
            coil("left-coil", "left-grip", &[Place::LeftGrip, Place::LeftTrigger]),
            coil("right-coil", "right-grip", &[Place::RightGrip, Place::RightTrigger]),
        ]
    }

    /// Four motors behind one way and the kernel's two behind another.
    fn six() -> Vec<Actuator> {
        let mut all = vec![
            motor("left-grip", &[Place::LeftGrip]),
            motor("right-grip", &[Place::RightGrip]),
            motor("left-trigger", &[Place::LeftTrigger]),
            motor("right-trigger", &[Place::RightTrigger]),
        ];
        all.extend(KERNEL_ACTUATORS);
        all
    }

    /// What happened to the fake controller, in order.
    type Log = Rc<RefCell<Vec<String>>>;

    struct Fake {
        actuators: Vec<Actuator>,
        log: Log,
        triggers: Option<[u8; 2]>,
        fail: Rc<RefCell<bool>>,
        /// Runs whenever the controller is listened to.
        on_poll: Option<Box<dyn FnMut()>>,
        /// The places a game vibrates by itself, when the controller can tell.
        game: Rc<RefCell<Option<[bool; 4]>>>,
        /// Whether a button was pressed since the last look, when its buttons can be seen.
        pressed: Option<Rc<RefCell<bool>>>,
        /// Where the waveforms for its coils end up.
        played: Played,
    }

    /// Every sample given to the coils of a fake controller.
    type Played = Arc<Mutex<Vec<f32>>>;

    struct FakeWave(Played);

    impl WaveOut for FakeWave {
        fn write(&mut self, samples: &[f32]) {
            self.0.lock().unwrap().extend_from_slice(samples);
        }

        fn facts(&self) -> Vec<(String, String)> {
            vec![("Waveform".to_string(), format!("{} samples", self.0.lock().unwrap().len()))]
        }
    }

    impl Rig for Fake {
        fn title(&self) -> String {
            "fake".to_string()
        }

        fn actuators(&self) -> Vec<Actuator> {
            self.actuators.clone()
        }

        fn apply(&mut self, levels: &[u8]) -> Result<(), String> {
            if *self.fail.borrow() {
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
            if let Some(hook) = &mut self.on_poll {
                hook();
            }
            Ok(())
        }

        fn facts(&self) -> Vec<(String, String)> {
            vec![("Vibration commands".to_string(), "4 sent, 4 answered".to_string())]
        }

        fn sensors(&self) -> Option<Sensors> {
            self.triggers
                .map(|[left, right]| Sensors { axes: vec![("LT", left), ("RT", right)], buttons: vec![] })
        }

        fn wave(&mut self) -> Result<Option<Box<dyn WaveOut>>, String> {
            let has_coils = self.actuators.iter().any(|actuator| actuator.takes == Takes::Waveform);
            Ok(has_coils.then(|| Box::new(FakeWave(Arc::clone(&self.played))) as Box<dyn WaveOut>))
        }

        fn presses(&mut self) -> Result<Pressed, String> {
            let pressed = self.pressed.clone().ok_or("no buttons")?;
            Ok(Box::new(move || Ok(Touch { pressed: pressed.replace(false), busy: true })))
        }

        fn game(&mut self, _now: Instant) -> Option<[bool; 4]> {
            *self.game.borrow()
        }
    }

    fn fake(actuators: Vec<Actuator>) -> Fake {
        Fake {
            actuators,
            log: Log::default(),
            triggers: None,
            fail: Rc::default(),
            on_poll: None,
            game: Rc::default(),
            pressed: None,
            played: Played::default(),
        }
    }

    struct Bench {
        session: Session,
        hearing: Mutex<Hearing>,
        log: Log,
        fail: Rc<RefCell<bool>>,
        game: Rc<RefCell<Option<[bool; 4]>>>,
        played: Played,
        now: Instant,
    }

    impl Bench {
        fn new(actuators: Vec<Actuator>, kernel: bool, triggers: Option<[u8; 2]>) -> Bench {
            Bench::with(actuators, Options { kernel, ..options(None) }, triggers)
        }

        fn with(actuators: Vec<Actuator>, options: Options, triggers: Option<[u8; 2]>) -> Bench {
            let rig = Fake { triggers, ..fake(actuators) };
            let (log, fail) = (Rc::clone(&rig.log), Rc::clone(&rig.fail));
            let (game, played) = (Rc::clone(&rig.game), Arc::clone(&rig.played));
            let hearing = Mutex::new(Hearing::new(0.0, 0, true));
            let now = Instant::now();
            let session = Session::start(Box::new(rig), &options, &hearing, now).unwrap();
            Bench { session, hearing, log, fail, game, played, now }
        }

        /// One tick of 50 ms with these strengths.
        fn tick(&mut self, strengths: [f32; 4]) -> Result<(), String> {
            self.now += TICK;
            self.session.tick(&self.hearing, strengths, TICK.as_secs_f32(), self.now, self.now)
        }

        /// Fifty milliseconds of sound, then the tick that acts on it.
        fn hear(&mut self, sound: &[(f32, f32)]) {
            self.now += TICK;
            let strengths = {
                let mut hearing = locked(&self.hearing);
                hearing.feed(&bytes_of(sound), self.now);
                hearing.take(self.now).0
            };
            self.session.tick(&self.hearing, strengths, TICK.as_secs_f32(), self.now, self.now).unwrap();
        }

        fn log(&self) -> Vec<String> {
            self.log.borrow().clone()
        }

        fn played(&self) -> Vec<f32> {
            self.played.lock().unwrap().clone()
        }
    }

    fn bytes_of(samples: &[(f32, f32)]) -> Vec<u8> {
        samples.iter().flat_map(|(l, r)| [l.to_ne_bytes(), r.to_ne_bytes()]).flatten().collect()
    }

    fn low_tone(seconds: f32) -> Vec<(f32, f32)> {
        (0..(seconds * RATE as f32) as usize)
            .map(|i| 0.5 * (TAU * 60.0 * i as f32 / RATE as f32).sin())
            .map(|sample| (sample, sample))
            .collect()
    }

    #[test]
    fn sound_may_arrive_in_pieces_of_any_size() {
        let bytes = bytes_of(&low_tone(0.2));
        let now = Instant::now();
        let mut whole = Hearing::new(0.0, 0, true);
        whole.feed(&bytes, now);
        let mut pieces = Hearing::new(0.0, 0, true);
        for piece in bytes.chunks(13) {
            pieces.feed(piece, now);
        }
        let (expected, loudest, arrived) = whole.take(now);
        assert_eq!(pieces.take(now), (expected, loudest, arrived));
        assert!(expected[0] > 0.9 && loudest > 0.49, "{expected:?} {loudest}");
        assert!((arrived - 0.2).abs() < 0.001, "{arrived}");
        assert_eq!(whole.take(now).2, 0.0, "what arrived is counted once");
        assert!(pieces.rest.is_empty());
    }

    #[test]
    fn gain_is_in_decibels() {
        let bytes = bytes_of(&[(0.1, -0.05)]);
        let now = Instant::now();
        let mut louder = Hearing::new(20.0, 0, true);
        louder.feed(&bytes, now);
        assert!((louder.take(now).1 - 1.0).abs() < 1e-4);
    }

    #[test]
    fn sound_that_stopped_arriving_moves_nothing() {
        let start = Instant::now();
        let mut hearing = Hearing::new(0.0, 0, true);
        assert_eq!(hearing.take(start).0, [0.0; 4], "nothing was heard yet");
        hearing.feed(&bytes_of(&low_tone(0.2)), start);
        // The last thing heard was loud, and then the sound stopped arriving.
        assert!(hearing.take(start + Duration::from_millis(100)).0[0] > 0.5);
        hearing.feed(&bytes_of(&low_tone(0.2)), start + Duration::from_millis(100));
        assert_eq!(hearing.take(start + Duration::from_millis(100) + STALE).0, [0.0; 4]);
    }

    #[test]
    fn the_way_with_the_most_motors_is_driven() {
        assert_eq!(choose(&six(), false), [0, 1, 2, 3]);
        assert_eq!(choose(&six(), true), [4, 5]);
        assert_eq!(choose(&KERNEL_ACTUATORS, false), [0, 1]);
        // Asking for the kernel's two on a controller without them changes nothing.
        assert_eq!(choose(&six()[..4], true), [0, 1, 2, 3]);
        // Of two ways with as many motors the first is taken.
        let mut two_pairs = KERNEL_ACTUATORS.to_vec();
        two_pairs.extend([motor("left-grip", &[Place::LeftGrip]), motor("right-grip", &[Place::RightGrip])]);
        assert_eq!(choose(&two_pairs, false), [0, 1]);
        assert_eq!(choose(&[], false), Vec::<usize>::new());
    }

    #[test]
    fn a_trigger_counts_as_held_from_a_reading() {
        let sensors =
            |left, right| Some(Sensors { axes: vec![("LT", left), ("RT", right)], buttons: vec![] });
        assert_eq!(held(sensors(0, 255)), Some([false, true]));
        assert_eq!(held(sensors(HELD_FROM, HELD_FROM - 1)), Some([true, false]));
        assert_eq!(held(None), None);
    }

    #[test]
    fn nothing_is_written_before_there_is_something_to_say() {
        let mut bench = Bench::new(six(), false, None);
        for _ in 0..10 {
            bench.tick([0.0; 4]).unwrap();
        }
        assert_eq!(bench.log(), Vec::<String>::new());
    }

    #[test]
    fn only_the_chosen_way_is_ever_driven() {
        let mut bench = Bench::new(six(), false, None);
        bench.tick([1.0; 4]).unwrap();
        assert_eq!(bench.log(), ["apply [80, 80, 80, 80, 0, 0]"]);
        let mut bench = Bench::new(six(), true, None);
        bench.tick([1.0; 4]).unwrap();
        assert_eq!(bench.log(), ["apply [0, 0, 0, 0, 80, 80]"]);
    }

    #[test]
    fn a_change_is_sent_once_and_a_lasting_drive_is_said_again() {
        let mut bench = Bench::new(six(), false, None);
        let burst = [0.0, 0.0, 0.0, 0.5];
        bench.tick(burst).unwrap();
        assert_eq!(bench.log(), ["apply [0, 0, 0, 50, 0, 0]"]);
        // The same for a second: nothing more until it is time to say it again.
        for _ in 0..19 {
            bench.tick(burst).unwrap();
        }
        assert_eq!(bench.log().len(), 1);
        bench.tick(burst).unwrap();
        assert_eq!(bench.log(), ["apply [0, 0, 0, 50, 0, 0]", "renew"]);
        // Off is sent once and never said again.
        for _ in 0..60 {
            bench.tick([0.0; 4]).unwrap();
        }
        assert_eq!(bench.log(), ["apply [0, 0, 0, 50, 0, 0]", "renew", "apply [0, 0, 0, 0, 0, 0]"]);
    }

    #[test]
    fn a_trigger_motor_waits_for_its_trigger() {
        let burst = [0.0, 0.0, 1.0, 1.0];
        let mut bench = Bench::new(six(), false, Some([0, 200]));
        bench.tick(burst).unwrap();
        assert_eq!(bench.log(), ["apply [80, 0, 0, 80, 0, 0]"], "left is not held: its grip takes the burst");
        // The kernel's two are not at a trigger and never wait.
        let mut bench = Bench::new(six(), true, Some([0, 0]));
        bench.tick(burst).unwrap();
        assert_eq!(bench.log(), ["apply [0, 0, 0, 0, 0, 80]"]);
    }

    #[test]
    fn only_a_press_lets_the_sound_through_when_asked() {
        let pressed = Rc::new(RefCell::new(false));
        let hearing = Mutex::new(Hearing::new(0.0, 0, true));
        let rig = Fake { pressed: Some(Rc::clone(&pressed)), ..fake(six()) };
        let log = Rc::clone(&rig.log);
        let asked = Options { presses: ByPresses::Only, ..options(None) };
        let mut now = Instant::now();
        let mut session = Session::start(Box::new(rig), &asked, &hearing, now).unwrap();
        let mut beat = |session: &mut Session| {
            for strengths in [[1.0, 1.0, 0.0, 0.0], [0.0; 4]] {
                now += TICK;
                session.tick(&hearing, strengths, TICK.as_secs_f32(), now, now).unwrap();
            }
        };
        beat(&mut session);
        assert!(log.borrow().is_empty(), "a sound nobody caused");
        *pressed.borrow_mut() = true;
        beat(&mut session);
        assert!(log.borrow()[0].starts_with("apply [80, 80"), "{:?}", log.borrow());
        // A controller whose buttons cannot be seen is refused, not driven by every sound.
        let blind = Session::start(Box::new(fake(six())), &asked, &hearing, now);
        assert_eq!(blind.err(), Some("no buttons".to_string()));
    }

    #[test]
    fn a_trace_tells_what_was_heard_pressed_and_told() {
        let value = |line: &[(&'static str, f32)], key: &str| {
            line.iter().find(|(name, _)| *name == key).map(|(_, value)| *value)
        };
        let heard = Heard {
            low: 0.5,
            low_kept: 0.05,
            high: 0.1,
            high_kept: 0.0,
            texture: 0.02,
            noise: 0.8,
            beeps: 1.0,
        };

        // A controller whose buttons are not looked at, and that cannot tell about a game.
        let mut bench = Bench::new(six(), false, None);
        assert_eq!(
            bench.session.traced(0.0, (Heard::default(), 0.0, 1.0), [0.0; 4]),
            None,
            "before anything"
        );
        bench.tick([0.0; 4]).unwrap();
        assert_eq!(bench.session.traced(0.0, (Heard::default(), 0.0, 1.0), [0.0; 4]), None, "silence");
        assert_eq!(bench.session.traced(TRACE_FROM / 2.0, (heard, 0.0, 1.0), [0.0; 4]), None, "too soft");
        let line =
            bench.session.traced(0.5, (heard, 0.25, 1.0), [0.0; 4]).expect("a sound that nothing came of");
        let keys: Vec<&str> = line.iter().map(|(name, _)| *name).collect();
        assert_eq!(
            keys,
            [
                "loud",
                "boost",
                "low",
                "low-kept",
                "high",
                "high-kept",
                "music",
                "noise",
                "texture",
                "beeps",
                "signal-left-grip",
                "signal-right-grip",
                "signal-left-trigger",
                "signal-right-trigger",
                "left-grip",
                "right-grip",
                "left-trigger",
                "right-trigger"
            ]
        );
        let numbers: Vec<f32> = line.iter().take(10).map(|(_, value)| *value).collect();
        assert_eq!(numbers, [-6.0, 0.0, -6.0, -26.0, -20.0, -99.0, 25.0, 80.0, -34.0, 100.0]);
        // What is believed of the sound comes last, and only with a model.
        assert_eq!(with_kind(line.clone(), None), line);
        let named = with_kind(line.clone(), Some((-1.0, true)));
        assert_eq!(named[..line.len()], line[..]);
        // Not "kind": every line of a record has that name already, for what sort of line it is.
        assert_eq!(named[line.len()..], [("effect", -1.0), ("known", 1.0)]);
        assert_eq!(value(&with_kind(line.clone(), Some((1.0, false))), "known"), Some(0.0));
        // The motors still run after the sound: that is worth a line too.
        bench.tick([1.0, 0.0, 0.0, 0.0]).unwrap();
        let line = bench.session.traced(0.0, (Heard::default(), 0.0, 1.0), [1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(value(&line, "signal-left-grip"), Some(100.0));
        assert_eq!(value(&line, "left-grip"), Some(80.0));
        assert_eq!(value(&line, "right-grip"), Some(0.0));
        // Once it can tell about a game, the line says whether one vibrates.
        *bench.game.borrow_mut() = Some([false; 4]);
        bench.tick([1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(
            value(&bench.session.traced(0.5, (heard, 0.0, 1.0), [0.0; 4]).unwrap(), "game"),
            Some(0.0)
        );
        *bench.game.borrow_mut() = Some([true, true, false, false]);
        bench.tick([1.0, 0.0, 0.0, 0.0]).unwrap();
        assert_eq!(
            value(&bench.session.traced(0.5, (heard, 0.0, 1.0), [0.0; 4]).unwrap(), "game"),
            Some(1.0)
        );

        // A controller whose buttons are looked at: a press, and what it left of the signal.
        let pressed = Rc::new(RefCell::new(false));
        let hearing = Mutex::new(Hearing::new(0.0, 0, true));
        let rig = Fake { pressed: Some(Rc::clone(&pressed)), ..fake(six()) };
        let asked = Options { presses: ByPresses::Stronger, ..options(None) };
        let mut now = Instant::now();
        let mut session = Session::start(Box::new(rig), &asked, &hearing, now).unwrap();
        let mut tick = |session: &mut Session| {
            now += TICK;
            session.tick(&hearing, [1.0, 1.0, 0.0, 0.0], TICK.as_secs_f32(), now, now).unwrap();
            session.traced(0.5, (heard, 0.0, 1.0), [1.0, 1.0, 0.0, 0.0]).unwrap()
        };
        let before = tick(&mut session);
        assert_eq!(
            [value(&before, "pressed"), value(&before, "busy"), value(&before, "answer")],
            [Some(0.0), Some(1.0), Some(40.0)]
        );
        *pressed.borrow_mut() = true;
        let after = tick(&mut session);
        assert_eq!([value(&after, "pressed"), value(&after, "answer")], [Some(1.0), Some(100.0)]);
        assert_eq!(value(&after, "left-grip"), Some(80.0));
        // The report counts the presses, and starts over.
        assert!(session.report(&hearing).contains("; presses: 1"), "{}", session.summary(&hearing));
        assert!(session.report(&hearing).contains("; presses: 0"));
        assert!(session.summary(&hearing).contains("; presses: 1"));
        // A silent moment with a finger on a button is still a line: it tells who played.
        now += TICK;
        session.tick(&hearing, [0.0; 4], TICK.as_secs_f32(), now, now).unwrap();
        assert!(session.traced(0.0, (Heard::default(), 0.0, 1.0), [0.0; 4]).is_some());
    }

    #[test]
    fn every_tick_is_noted_only_when_asked() {
        let dir = std::env::temp_dir().join(format!("pad-haptics-trace-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let ticks = |trace: bool, name: &str| -> Vec<String> {
            let path = dir.join(name);
            let hearing = Arc::new(Mutex::new(Hearing::new(0.0, 0, true)));
            locked(&hearing).feed(&bytes_of(&low_tone(0.2)), Instant::now());
            let mut open = || -> Result<Box<dyn Rig>, String> {
                let ending = Arc::clone(&hearing);
                let on_poll = Box::new(move || locked(&ending).ended = Some("over".to_string()));
                Ok(Box::new(Fake { on_poll: Some(on_poll), ..fake(six()) }))
            };
            let mut journal = Journal::at(&path);
            let asked = Options { trace, ..options(None) };
            assert_eq!(follow(&hearing, &asked, &mut journal, &mut open, None), Ok(()));
            drop(journal);
            let record = std::fs::read_to_string(&path).unwrap();
            record.lines().filter(|line| line.contains("\"kind\":\"values\"")).map(str::to_string).collect()
        };
        assert_eq!(ticks(false, "plain.jsonl"), Vec::<String>::new());
        let noted = ticks(true, "traced.jsonl");
        assert_eq!(noted.len(), 1, "{noted:?}");
        // Half of full scale at 60 Hz is turned up to full scale: all of it is low, and the
        // grips are told.
        assert!(
            noted[0].contains("\"name\":\"tick\",\"loud\":-6,\"boost\":6,\"low\":0,\"low-kept\":0,"),
            "{}",
            noted[0]
        );
        assert!(noted[0].contains("\"signal-left-grip\":100,"), "{}", noted[0]);
        assert!(noted[0].contains("\"left-grip\":80,\"right-grip\":80,"), "{}", noted[0]);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_failure_switches_the_motors_off() {
        let mut bench = Bench::new(six(), false, None);
        bench.tick([1.0; 4]).unwrap();
        *bench.fail.borrow_mut() = true;
        assert_eq!(bench.tick([0.0, 0.0, 0.0, 1.0]), Err("unplugged".to_string()));
        assert_eq!(bench.log().last().map(String::as_str), Some("stop"));
        // After that the session starts from nothing.
        *bench.fail.borrow_mut() = false;
        bench.tick([0.0; 4]).unwrap();
        assert_eq!(bench.log().last().map(String::as_str), Some("stop"));
    }

    fn options(seconds: Option<u64>) -> Options {
        Options {
            wanted: None,
            most: 80,
            kernel: false,
            music: true,
            presses: ByPresses::Not,
            delay: 0,
            both: false,
            left_alone: [false; 4],
            from_stdin: true,
            dry: false,
            coils: false,
            seconds,
            beside: false,
            trace: false,
            kinds: false,
        }
    }

    #[test]
    fn the_listening_ends_with_the_command_and_leaves_the_motors_off() {
        let hearing = Arc::new(Mutex::new(Hearing::new(0.0, 0, true)));
        let log = Log::default();
        // Sound keeps arriving for as long as the test runs.
        let feeding = Arc::clone(&hearing);
        let mut open = || -> Result<Box<dyn Rig>, String> {
            let feeding = Arc::clone(&feeding);
            let on_poll = Box::new(move || locked(&feeding).feed(&bytes_of(&low_tone(0.05)), Instant::now()));
            Ok(Box::new(Fake { log: Rc::clone(&log), on_poll: Some(on_poll), ..fake(six()) }))
        };
        locked(&hearing).feed(&bytes_of(&low_tone(0.2)), Instant::now());
        let mut ward = Ward::start(&["sleep".to_string(), "0.3".to_string()], &[]).unwrap();
        let started = Instant::now();
        // With an end of its own, so that a listening that does not end with the command
        // fails here and does not wait for ever.
        let mut beside = options(Some(6));
        beside.beside = true;
        assert_eq!(follow(&hearing, &beside, &mut Journal::off(), &mut open, Some(&mut ward)), Ok(()));
        let took = started.elapsed();
        assert!(took >= Duration::from_millis(250) && took < Duration::from_secs(3), "{took:?}");
        assert!(log.borrow().iter().any(|line| line.starts_with("apply")), "it vibrated meanwhile");
        assert_eq!(log.borrow().last().map(String::as_str), Some("stop"));
        assert_eq!(ward.see_out(told), ExitCode::SUCCESS);
    }

    #[test]
    fn the_motors_are_off_when_the_sound_ends() {
        let hearing = Arc::new(Mutex::new(Hearing::new(0.0, 0, true)));
        locked(&hearing).feed(&bytes_of(&low_tone(0.2)), Instant::now());
        let log = Log::default();
        let mut open = || -> Result<Box<dyn Rig>, String> {
            // The sound ends while the controller is being listened to for the first time.
            let ending = Arc::clone(&hearing);
            let on_poll = Box::new(move || locked(&ending).ended = Some("over".to_string()));
            Ok(Box::new(Fake { log: Rc::clone(&log), on_poll: Some(on_poll), ..fake(six()) }))
        };
        assert_eq!(follow(&hearing, &options(None), &mut Journal::off(), &mut open, None), Ok(()));
        // The grips follow the low tone. Its start, which is there at once, may tick in
        // the triggers.
        let log = log.borrow();
        assert_eq!(log.len(), 2, "{log:?}");
        assert!(log[0].starts_with("apply [80, 80, ") && log[0].ends_with(", 0, 0]"), "{log:?}");
        assert_eq!(log[1], "stop");
    }

    #[test]
    fn taking_a_controller_that_cannot_be_watched_is_noted_once() {
        let dir = std::env::temp_dir().join(format!("pad-haptics-blind-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // How often the record says so after a short run on a controller of which `game`
        // is what can be told.
        let noted = |game: Option<[bool; 4]>, name: &str| -> usize {
            let path = dir.join(name);
            let hearing = Arc::new(Mutex::new(Hearing::new(0.0, 0, true)));
            locked(&hearing).feed(&bytes_of(&low_tone(0.2)), Instant::now());
            let mut open = || -> Result<Box<dyn Rig>, String> {
                let ending = Arc::clone(&hearing);
                let on_poll = Box::new(move || locked(&ending).ended = Some("over".to_string()));
                let rig = Fake { on_poll: Some(on_poll), ..fake(six()) };
                *rig.game.borrow_mut() = game;
                Ok(Box::new(rig))
            };
            let mut journal = Journal::at(&path);
            assert_eq!(follow(&hearing, &options(None), &mut journal, &mut open, None), Ok(()));
            drop(journal);
            let record = std::fs::read_to_string(&path).unwrap();
            record.lines().filter(|line| line.contains("\"name\":\"blind\"")).count()
        };
        assert_eq!(noted(None, "unseen.jsonl"), 1);
        assert_eq!(noted(Some([false; 4]), "seen.jsonl"), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn no_controller_is_looked_for_once_the_time_is_up() {
        let hearing = Mutex::new(Hearing::new(0.0, 0, true));
        let mut asked = 0;
        let mut open = || -> Result<Box<dyn Rig>, String> {
            asked += 1;
            Err("none".to_string())
        };
        assert_eq!(follow(&hearing, &options(Some(0)), &mut Journal::off(), &mut open, None), Ok(()));
        assert_eq!(asked, 0);
    }

    #[test]
    fn the_report_counts_and_starts_over() {
        let mut bench = Bench::new(six(), false, None);
        bench.tick([0.0, 0.0, 0.0, 0.5]).unwrap();
        bench.tick([0.0, 0.0, 0.0, 1.0]).unwrap();
        assert_eq!(
            bench.session.describe(),
            "fake: four: left-grip, right-grip, left-trigger, right-trigger"
        );
        assert_eq!(bench.session.now(), "left-grip   0  right-grip   0  left-trigger   0  right-trigger  80");
        assert_eq!(
            bench.session.report(&bench.hearing),
            "2 changes; left-grip up to 0, right-grip up to 0, left-trigger up to 0, right-trigger up to 80; \
             vibration commands: 4 sent, 4 answered"
        );
        assert!(bench.session.report(&bench.hearing).starts_with("0 changes; left-grip up to 0,"));
        // The whole run is still known when the last report has started over.
        assert!(
            bench.session.summary(&bench.hearing).starts_with("2 changes; ")
                && bench.session.summary(&bench.hearing).contains("right-trigger up to 80"),
            "{}",
            bench.session.summary(&bench.hearing)
        );
    }

    #[test]
    fn a_controller_with_nothing_to_drive_is_refused() {
        let hearing = Mutex::new(Hearing::new(0.0, 0, true));
        let start = |rig: Fake| Session::start(Box::new(rig), &options(None), &hearing, Instant::now());
        assert!(start(fake(Vec::new())).is_err());
        let unknown = Actuator { place: "elbow", ..motor("x", &[]) };
        assert!(start(fake(vec![unknown])).is_err());
    }

    #[test]
    fn the_dry_run_has_both_ways_and_the_stream_is_passive() {
        let dry = Dry::new(false);
        assert_eq!(choose(&dry.actuators(), false), [0, 1, 2, 3]);
        assert_eq!(choose(&dry.actuators(), true), [4, 5]);
        assert!(dry.actuators().iter().all(|actuator| actuator.takes == Takes::Strength));
        let mut coils = Dry::new(true);
        assert_eq!(choose(&coils.actuators(), false), [0, 1, 2, 3]);
        assert!(coils.actuators()[..4].iter().all(|actuator| actuator.takes == Takes::Waveform));
        assert!(coils.wave().unwrap().is_some() && Dry::new(false).wave().unwrap().is_none());
        // An idle desktop must not be kept awake, and a microphone must never be heard.
        assert!(STREAM.contains("node.passive = true"));
        assert!(STREAM.contains("stream.capture.sink = true"));
    }

    #[test]
    fn levels_read_as_decibels() {
        assert_eq!(decibels(1.0), "   0 dB");
        assert_eq!(decibels(0.1), " -20 dB");
        assert_eq!(decibels(0.0), " silent");
    }

    fn peak(samples: &[f32]) -> f32 {
        samples.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    /// Fifty milliseconds of a low tone, starting where the previous piece ended.
    fn low_piece(piece: usize) -> Vec<(f32, f32)> {
        let from = piece * RATE as usize / 20;
        (from..from + RATE as usize / 20)
            .map(|i| 0.5 * (TAU * 60.0 * i as f32 / RATE as f32).sin())
            .map(|sample| (sample, sample))
            .collect()
    }

    #[test]
    fn a_controller_with_coils_is_given_the_waveform_and_never_a_level() {
        let mut bench = Bench::new(two_coils(), false, None);
        for piece in 0..10 {
            bench.hear(&low_piece(piece));
        }
        assert_eq!(bench.log(), Vec::<String>::new(), "a level would make a coil play a tone of its own");
        let played = bench.played();
        assert_eq!(played.len(), 2 * 10 * RATE as usize / 20, "one sample for each coil at every instant");
        // The first piece moves nothing: no coil had a share of the waveform yet.
        assert_eq!(peak(&played[..2 * RATE as usize / 20]), 0.0);
        let late = &played[played.len() / 2..];
        assert!(peak(late) > 0.5 && peak(late) <= 0.8, "peak {}", peak(late));
        let left: Vec<f32> = late.iter().step_by(2).copied().collect();
        let right: Vec<f32> = late.iter().skip(1).step_by(2).copied().collect();
        assert_eq!(left, right, "the same sound on both sides moves both coils alike");
        assert!(bench.session.now().starts_with("left-coil  "), "{}", bench.session.now());
        assert!(bench.session.summary(&bench.hearing).contains("; waveform: "));
    }

    #[test]
    fn the_waveform_ends_with_the_controller() {
        let mut bench = Bench::new(two_coils(), false, None);
        for piece in 0..6 {
            bench.hear(&low_piece(piece));
        }
        bench.session.rest(&bench.hearing);
        let before = bench.played().len();
        locked(&bench.hearing).feed(&bytes_of(&low_piece(6)), bench.now);
        locked(&bench.hearing).feed(&bytes_of(&low_piece(7)), bench.now);
        let after = bench.played();
        assert!(after.len() > before, "the output is still there");
        assert!(peak(&after[after.len() - 2_400..]) < 0.001, "but nothing moves any more");
        bench.session.let_go(&bench.hearing);
        locked(&bench.hearing).feed(&bytes_of(&low_piece(8)), bench.now);
        assert_eq!(bench.played().len(), after.len(), "and then it is let go");
    }

    #[test]
    fn the_sound_gives_way_while_the_game_vibrates() {
        let mut bench = Bench::new(six(), false, None);
        *bench.game.borrow_mut() = Some([true, true, false, false]);
        bench.tick([1.0; 4]).unwrap();
        assert_eq!(bench.log(), ["apply [0, 0, 80, 80, 0, 0]"], "the grips are the game's");
        assert!(bench.session.now().ends_with("(the game vibrates)"), "{}", bench.session.now());
        bench.tick([1.0; 4]).unwrap();
        // The game lets go. The sound waits a moment and then comes back.
        *bench.game.borrow_mut() = Some([false; 4]);
        bench.tick([1.0; 4]).unwrap();
        assert_eq!(bench.log().len(), 1, "not at once: {:?}", bench.log());
        for _ in 0..20 {
            bench.tick([1.0; 4]).unwrap();
        }
        let last = bench.log().last().cloned().unwrap();
        assert!(last.starts_with("apply [") && !last.starts_with("apply [0, 0,"), "{last}");
        assert!(!bench.session.now().contains("game"));
        assert!(
            bench.session.summary(&bench.hearing).contains("; the game vibrated for 0.1 s"),
            "{}",
            bench.session.summary(&bench.hearing)
        );
    }

    #[test]
    fn a_controller_that_cannot_be_watched_is_said_to_be_one() {
        let now = Instant::now();
        // Nothing can tell what a game does with this controller.
        let mut bench = Bench::with(six(), options(None), None);
        assert_eq!(bench.session.blind(now), Some(BLIND));
        // A game that is seen, rumbling or not, is no reason to say anything.
        *bench.game.borrow_mut() = Some([false; 4]);
        assert_eq!(bench.session.blind(now), None);
        *bench.game.borrow_mut() = Some([true; 4]);
        assert_eq!(bench.session.blind(now), None);
        // And whoever asked for both never meant the sound to give way.
        let mut bench = Bench::with(six(), Options { both: true, ..options(None) }, None);
        assert_eq!(bench.session.blind(now), None);
    }

    #[test]
    fn with_both_the_sound_does_not_give_way() {
        let mut bench = Bench::with(six(), Options { both: true, ..options(None) }, None);
        *bench.game.borrow_mut() = Some([true; 4]);
        bench.tick([1.0; 4]).unwrap();
        assert_eq!(bench.log(), ["apply [80, 80, 80, 80, 0, 0]"]);
        assert!(!bench.session.summary(&bench.hearing).contains("game"));
    }

    #[test]
    fn a_coil_gives_way_to_the_game_too() {
        let mut bench = Bench::new(two_coils(), false, None);
        *bench.game.borrow_mut() = Some([true, true, false, false]);
        for piece in 0..10 {
            bench.hear(&low_piece(piece));
        }
        assert_eq!(peak(&bench.played()), 0.0);
    }

    #[test]
    fn sound_can_be_held_back() {
        let start = Instant::now();
        let mut hearing = Hearing::new(0.0, 100, true);
        hearing.feed(&bytes_of(&low_piece(0)), start);
        assert_eq!(hearing.take(start).0, [0.0; 4], "nothing is acted on for a tenth of a second");
        hearing.feed(&bytes_of(&low_piece(1)), start);
        hearing.feed(&bytes_of(&low_piece(2)), start);
        assert!(hearing.take(start).0[0] > 0.5);

        // A sound that stopped arriving is not felt when the next one starts.
        let mut hearing = Hearing::new(0.0, 100, true);
        hearing.feed(&bytes_of(&low_piece(0)), start);
        let later = start + Duration::from_secs(5);
        assert_eq!(hearing.take(later).0, [0.0; 4]);
        let silence = vec![(0.0, 0.0); RATE as usize / 2];
        hearing.feed(&bytes_of(&silence), later);
        assert_eq!(hearing.take(later).0, [0.0; 4]);
    }

    #[test]
    fn the_coils_of_a_dry_run_say_how_far_they_move() {
        let mut wave = DryWave::new(vec!["left-grip", "right-grip"]);
        let window = DRY_WINDOW as usize;
        let mut moving = vec![0.0; 2 * window];
        moving[100] = -0.5;
        moving[2 * window - 1] = 0.004;
        // The last instant of a window is left out here, so that the line can be read.
        wave.write(&moving[..2 * window - 2]);
        wave.furthest[1] = wave.furthest[1].max(moving[2 * window - 1]);
        wave.instants += 1;
        assert_eq!(wave.window().as_deref(), Some("    0.05 s  wave  left-grip 50"));
        wave.instants += DRY_WINDOW;
        assert_eq!(wave.window().as_deref(), Some("    0.10 s  wave  still"));
        wave.instants += DRY_WINDOW;
        assert_eq!(wave.window(), None, "stillness is said once");
        assert_eq!(
            wave.facts(),
            [("Waveform".to_string(), "0.1 s made, moving up to 50 percent of all the way".to_string())]
        );
    }

    #[test]
    fn options_that_make_no_sense_are_refused_before_anything_starts() {
        let run_with = |words: &[&str]| run(Args::new(words.iter().map(|word| word.to_string()).collect()));
        assert!(run_with(&["--coils"]).unwrap_err().contains("--dry-run"));
        assert!(run_with(&["--delay", "501"]).unwrap_err().contains("--delay"));
        assert!(run_with(&["--max", "5"]).unwrap_err().contains("--max"));
        assert!(run_with(&["--gain", "90"]).unwrap_err().contains("--gain"));
        assert!(run_with(&["--leave", "sticks"]).unwrap_err().contains("\"sticks\""));
    }

    #[test]
    fn places_to_leave_alone_are_named_one_by_one_or_by_kind() {
        assert_eq!(places_named("triggers"), Ok([false, false, true, true]));
        assert_eq!(places_named("grips"), Ok([true, true, false, false]));
        assert_eq!(places_named("left-grip, right-trigger"), Ok([true, false, false, true]));
        assert_eq!(places_named("grips,triggers"), Ok([true; 4]));
        assert!(places_named("").is_err());
        assert!(places_named("triggers,").is_err());
    }

    #[test]
    fn a_place_that_is_left_alone_gets_nothing_from_the_sound() {
        let leave_triggers = Options { left_alone: [false, false, true, true], ..options(None) };
        let mut bench = Bench::with(six(), leave_triggers, Some([255, 255]));
        for _ in 0..30 {
            bench.tick([1.0; 4]).unwrap();
        }
        let levels = applied(&bench.log());
        assert!(levels.iter().all(|l| l[2] == 0 && l[3] == 0), "{levels:?}");
        assert_eq!(levels[0], [80, 80, 0, 0, 0, 0]);
        assert!(!bench.session.now().contains("game"), "nobody said that a game vibrates");

        // With coils too: the part of a trigger that is left alone does not move to its grip.
        let mut bench = Bench::with(
            coils_and_triggers(),
            Options { left_alone: [false, false, true, true], ..options(None) },
            Some([0, 0]),
        );
        for _ in 0..4 {
            bench.hear(&quiet_piece());
        }
        bench.hear(&high_piece(0));
        bench.hear(&quiet_piece());
        assert!(peak(&bench.played()) < 0.02, "{}", peak(&bench.played()));
    }

    /// Two coils in the grips and a motor in every trigger.
    fn coils_and_triggers() -> Vec<Actuator> {
        vec![
            coil("left-grip", "left-grip", &[Place::LeftGrip]),
            coil("right-grip", "right-grip", &[Place::RightGrip]),
            motor("left-trigger", &[Place::LeftTrigger]),
            motor("right-trigger", &[Place::RightTrigger]),
        ]
    }

    /// Fifty milliseconds of a high tone, as loud from the first sample on.
    fn high_piece(piece: usize) -> Vec<(f32, f32)> {
        let from = piece * RATE as usize / 20;
        (from..from + RATE as usize / 20)
            .map(|i| 0.6 * (TAU * 2_000.0 * i as f32 / RATE as f32).sin())
            .map(|sample| (sample, sample))
            .collect()
    }

    fn quiet_piece() -> Vec<(f32, f32)> {
        vec![(0.0, 0.0); RATE as usize / 20]
    }

    /// The levels of every `apply` in the log.
    fn applied(log: &[String]) -> Vec<Vec<u8>> {
        log.iter()
            .filter_map(|line| line.strip_prefix("apply [")?.strip_suffix(']'))
            .map(|levels| levels.split(", ").map(|level| level.parse().unwrap()).collect())
            .collect()
    }

    #[test]
    fn a_sudden_sound_goes_to_a_held_trigger_and_a_low_one_to_the_coils() {
        let mut bench = Bench::new(coils_and_triggers(), false, Some([255, 255]));
        for _ in 0..4 {
            bench.hear(&quiet_piece());
        }
        bench.hear(&high_piece(0));
        bench.hear(&quiet_piece());
        let levels = applied(&bench.log());
        assert!(!levels.is_empty(), "{:?}", bench.log());
        assert!(
            levels.iter().all(|l| l.len() == 4 && l[0] == 0 && l[1] == 0),
            "a coil is never given a level"
        );
        let strongest = levels.iter().map(|l| l[2].min(l[3])).max().unwrap();
        assert!(strongest >= 40, "both triggers shake: {levels:?}");
        assert!(peak(&bench.played()) < 0.02, "and the coils have no part in it: {}", peak(&bench.played()));

        // A low sound is the other way round.
        let mut bench = Bench::new(coils_and_triggers(), false, Some([255, 255]));
        for piece in 0..8 {
            bench.hear(&low_piece(piece));
        }
        // The coils play it and are given no level. Its start, which is there at once, is
        // all that the triggers get of it.
        let levels = applied(&bench.log());
        assert!(levels.iter().all(|l| l[0] == 0 && l[1] == 0), "{:?}", bench.log());
        assert!(levels.iter().skip(1).all(|l| l == &[0, 0, 0, 0]), "{:?}", bench.log());
        assert!(peak(&bench.played()) > 0.5);
    }

    #[test]
    fn a_sudden_sound_goes_to_the_coil_of_a_trigger_that_is_not_held() {
        let mut bench = Bench::new(coils_and_triggers(), false, Some([0, 255]));
        for _ in 0..4 {
            bench.hear(&quiet_piece());
        }
        bench.hear(&high_piece(0));
        bench.hear(&quiet_piece());
        let levels = applied(&bench.log());
        assert!(levels.iter().all(|l| l[2] == 0), "nobody feels a trigger that is not touched: {levels:?}");
        assert!(levels.iter().any(|l| l[3] >= 40), "the held one shakes: {levels:?}");
        let played = bench.played();
        let left: Vec<f32> = played.iter().step_by(2).copied().collect();
        let right: Vec<f32> = played.iter().skip(1).step_by(2).copied().collect();
        assert!(peak(&left) > 0.2, "the left grip ticks in its place: {}", peak(&left));
        assert!(peak(&right) < 0.02, "the right grip has nothing to add: {}", peak(&right));
    }
}
