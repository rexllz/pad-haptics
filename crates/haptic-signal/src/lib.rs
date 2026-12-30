//! One vibration signal for every controller.
//!
//! The signal is a waveform for every place on a controller where vibration can be felt. A
//! source makes it once, as faithful as it can. What a controller does with it depends on
//! its motors: a motor that can follow a waveform is given the waveform, a motor that only
//! knows "how strong" is given the strength of the waveform over time, and a place without a
//! motor is given nothing.
//!
//! The steps, each its own type:
//!
//! - [`FromSound`] makes the signal from what a game plays, the one source every game has.
//! - [`Strengths`] reduces the signal to "how strong" for motors that know nothing else.
//! - [`Yield`] leaves a place to the game while the game itself drives it.
//! - [`Drive`] decides what the motors a controller really has are given: percent for a
//!   motor that only knows "how strong", and a share of the waveform for one that follows it.
//! - [`Mix`] puts the waveforms together for the motors that follow one.
//!
//! Nothing here touches a device or a clock, so all of it is tested with numbers.

#![forbid(unsafe_code)]

use std::f64::consts::PI;

/// A place on a controller where vibration can be felt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Place {
    LeftGrip,
    RightGrip,
    LeftTrigger,
    RightTrigger,
}

impl Place {
    pub const ALL: [Place; 4] = [Place::LeftGrip, Place::RightGrip, Place::LeftTrigger, Place::RightTrigger];

    /// Position in a [`Frame`].
    pub const fn index(self) -> usize {
        self as usize
    }

    pub const fn id(self) -> &'static str {
        match self {
            Place::LeftGrip => "left-grip",
            Place::RightGrip => "right-grip",
            Place::LeftTrigger => "left-trigger",
            Place::RightTrigger => "right-trigger",
        }
    }

    pub fn from_id(id: &str) -> Option<Place> {
        Place::ALL.into_iter().find(|place| place.id() == id)
    }
}

/// One instant of the signal: a sample of the waveform of every place, in the order of
/// [`Place::ALL`]. The grips come first and the triggers second, left before right.
pub type Frame = [f32; 4];

/// The two sides of a controller, left first.
const SIDES: usize = 2;

/// A second-order filter.
#[derive(Debug, Clone, Copy)]
struct Biquad {
    b0: f64,
    b1: f64,
    b2: f64,
    a1: f64,
    a2: f64,
    z1: f64,
    z2: f64,
}

impl Biquad {
    fn new(rate: f64, hz: f64, q: f64, high_pass: bool) -> Biquad {
        let (sin, cos) = (2.0 * PI * hz / rate).sin_cos();
        let alpha = sin / (2.0 * q);
        let a0 = 1.0 + alpha;
        let (edge, middle) =
            if high_pass { ((1.0 + cos) / 2.0, -(1.0 + cos)) } else { ((1.0 - cos) / 2.0, 1.0 - cos) };
        Biquad {
            b0: edge / a0,
            b1: middle / a0,
            b2: edge / a0,
            a1: -2.0 * cos / a0,
            a2: (1.0 - alpha) / a0,
            z1: 0.0,
            z2: 0.0,
        }
    }

    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.z1;
        self.z1 = self.b1 * x - self.a1 * y + self.z2;
        self.z2 = self.b2 * x - self.a2 * y;
        y
    }
}

/// Two second-order filters in a row that fall off four times as steeply as one.
#[derive(Debug, Clone, Copy)]
struct Steep([Biquad; 2]);

impl Steep {
    /// The two quality factors that make the pair as flat as possible before the corner.
    const Q: [f64; 2] = [0.541_196_1, 1.306_563];

    fn new(rate: f64, hz: f64, high_pass: bool) -> Steep {
        Steep(Steep::Q.map(|q| Biquad::new(rate, hz, q, high_pass)))
    }

    fn run(&mut self, x: f64) -> f64 {
        let x = self.0[0].run(x);
        self.0[1].run(x)
    }
}

/// Follows the level of a waveform, rising and falling at its own two speeds.
#[derive(Debug, Clone, Copy)]
struct Follower {
    up: f32,
    down: f32,
    value: f32,
}

impl Follower {
    /// `ms` is how long a rise and a fall take, in milliseconds.
    fn new(rate: f32, ms: (f32, f32)) -> Follower {
        let per_sample = |ms: f32| 1.0 - (-1000.0 / (rate * ms)).exp();
        Follower { up: per_sample(ms.0), down: per_sample(ms.1), value: 0.0 }
    }

    fn run(&mut self, level: f32) -> f32 {
        let step = if level > self.value { self.up } else { self.down };
        self.value += step * (level - self.value);
        self.value
    }
}

/// Below this there is only drift, nothing a hand can feel.
const BODY_FROM_HZ: f64 = 25.0;
/// The low end of a sound, up to here, is what shakes a body. It goes to the grips as it is.
/// The corner is under the pitch of most voices, so that speech does not reach the grips.
const BODY_TO_HZ: f64 = 90.0;
/// Above this a sound is heard more than felt. Only its sudden starts go to the triggers.
const EDGE_FROM_HZ: f64 = 300.0;
/// How the level of the upper band is followed: rise and fall in milliseconds.
const NOW_MS: (f32, f32) = (0.2, 10.0);
/// The same, slower: what the level was a moment ago. A sound that arrives more slowly than
/// this rises, a voice for one, never gets far ahead of it.
const BEFORE_MS: (f32, f32) = (8.0, 250.0);
/// A sound is sudden while it is more than this many times louder than a moment ago.
const SUDDEN: f32 = 2.0;
/// Below this level of the upper band nothing counts as sudden: 50 dB under full scale.
const QUIET: f32 = 0.003;
/// Samples are limited to this before they reach a filter, whatever a source sends.
const LOUDEST_SAMPLE: f32 = 4.0;

/// One channel of sound on its way to one side of the controller.
#[derive(Debug, Clone, Copy)]
struct Side {
    drift: Biquad,
    body: Steep,
    edge: Steep,
    now: Follower,
    before: Follower,
}

impl Side {
    fn new(rate: u32) -> Side {
        let hz = f64::from(rate);
        Side {
            drift: Biquad::new(hz, BODY_FROM_HZ, std::f64::consts::FRAC_1_SQRT_2, true),
            body: Steep::new(hz, BODY_TO_HZ, false),
            edge: Steep::new(hz, EDGE_FROM_HZ, true),
            now: Follower::new(rate as f32, NOW_MS),
            before: Follower::new(rate as f32, BEFORE_MS),
        }
    }

    /// The waveform for the grip and the waveform for the trigger of this side.
    fn run(&mut self, sample: f32) -> (f32, f32) {
        // One sample that is not a number would stay in a filter for ever.
        let x =
            if sample.is_finite() { f64::from(sample.clamp(-LOUDEST_SAMPLE, LOUDEST_SAMPLE)) } else { 0.0 };
        let body = self.body.run(self.drift.run(x)) as f32;
        let upper = self.edge.run(x) as f32;
        let now = self.now.run(upper.abs());
        let before = self.before.run(upper.abs());
        let open = if now > QUIET { (1.0 - SUDDEN * before / now).clamp(0.0, 1.0) } else { 0.0 };
        (body, upper * open)
    }
}

/// Sound to the signal.
///
/// What a game plays is the only thing every game has, so this is the source that always
/// exists. The low end goes to the grips as it is, left to left and right to right. Of the
/// rest only the first moment of every sudden sound goes to the triggers: a shot or a hit
/// passes, a voice or a held note does not.
///
/// The sound of a whole game is one mix, so music is in it too. Telling music from effects
/// is a later step and not done here.
#[derive(Debug, Clone)]
pub struct FromSound {
    sides: [Side; SIDES],
}

impl FromSound {
    /// `rate` is the number of samples of sound in a second.
    pub fn new(rate: u32) -> FromSound {
        FromSound { sides: [Side::new(rate); SIDES] }
    }

    /// One sample of stereo sound in, one instant of the signal out.
    pub fn push(&mut self, left: f32, right: f32) -> Frame {
        let (left_grip, left_trigger) = self.sides[0].run(left);
        let (right_grip, right_trigger) = self.sides[1].run(right);
        [left_grip, right_grip, left_trigger, right_trigger]
    }
}

/// How the strength of a grip waveform is followed: rise and fall in milliseconds. The fall
/// is slow enough for a motor that is told its strength twenty times a second.
const GRIP_MS: (f32, f32) = (2.0, 80.0);
/// The same for a trigger waveform, which is made of short bursts.
const TRIGGER_MS: (f32, f32) = (0.5, 60.0);
/// The loudest waveform lately is full strength, and this many decibels below it is nothing.
const RANGE_DB: f32 = 20.0;
/// What counts as full strength never drops below these levels, for the grips and for the
/// triggers. Without a floor the hiss of a quiet scene would be turned up to full strength.
/// They are 16 dB and 12 dB under full scale, so nothing softer than 36 dB and 32 dB under
/// full scale is ever felt.
const QUIETEST_FULL: [f32; 2] = [0.16, 0.25];
/// How fast a loud moment is forgotten: 6 dB in 20 seconds.
const FORGET_DB_PER_SECOND: f32 = 0.3;

/// The signal reduced to "how strong", for motors that know nothing else.
///
/// Loudness is relative: the loudest thing lately is full strength. A game that plays
/// quietly and one that plays loudly then feel the same, and one loud moment does not make
/// everything after it feel like nothing for long.
#[derive(Debug, Clone)]
pub struct Strengths {
    followers: [Follower; 4],
    /// The highest level of every waveform since the last [`Strengths::take`].
    peak: [f32; 4],
    /// The level that is full strength, for the grips and for the triggers. Both sides share
    /// one, so left and right keep their balance.
    full: [f32; 2],
    /// What `full` is multiplied by with every sample.
    forget: f32,
}

impl Strengths {
    pub fn new(rate: u32) -> Strengths {
        let rate = rate as f32;
        let grip = Follower::new(rate, GRIP_MS);
        let trigger = Follower::new(rate, TRIGGER_MS);
        Strengths {
            followers: [grip, grip, trigger, trigger],
            peak: [0.0; 4],
            full: QUIETEST_FULL,
            forget: 10f32.powf(-FORGET_DB_PER_SECOND / 20.0 / rate),
        }
    }

    pub fn push(&mut self, frame: Frame) {
        for (full, quietest) in self.full.iter_mut().zip(QUIETEST_FULL) {
            *full = (*full * self.forget).max(quietest);
        }
        for (i, sample) in frame.into_iter().enumerate() {
            let level = self.followers[i].run(if sample.is_finite() { sample.abs() } else { 0.0 });
            self.peak[i] = self.peak[i].max(level);
            self.full[i / SIDES] = self.full[i / SIDES].max(level);
        }
    }

    /// The level that is full strength right now, for the grips and for the triggers. A
    /// waveform divided by it peaks near 1 at the loudest moments lately.
    pub fn full(&self) -> [f32; 2] {
        self.full
    }

    /// The strength of every place since the last call, 0 to 1, in the order of
    /// [`Place::ALL`]. A burst between two calls is not lost: the highest level counts.
    pub fn take(&mut self) -> [f32; 4] {
        let mut strengths = [0.0; 4];
        for i in 0..4 {
            strengths[i] = strength(self.peak[i], self.full[i / SIDES]);
            self.peak[i] = self.followers[i].value;
        }
        strengths
    }
}

fn strength(level: f32, full: f32) -> f32 {
    if level <= 0.0 {
        return 0.0;
    }
    (1.0 + 20.0 * (level / full).log10() / RANGE_DB).clamp(0.0, 1.0)
}

/// How long a place stays with the game after the game let go of it, in seconds. Rumble in
/// a game comes in runs with short gaps, and the sound should not jump into every gap.
const HOLD_SECONDS: f32 = 0.3;
/// How long the sound then takes to come back, in seconds.
const BACK_SECONDS: f32 = 0.5;

/// Leaves a place to the game while the game drives it.
///
/// A game that vibrates a controller knows better than its sound what a moment should feel
/// like. So the sound only fills what the game leaves alone: the places a game cannot reach,
/// and every place of a game that does not vibrate at all.
#[derive(Debug, Clone)]
pub struct Yield {
    /// How long ago the game last drove every place, in seconds.
    quiet: [f32; 4],
}

impl Default for Yield {
    fn default() -> Yield {
        Yield::new()
    }
}

impl Yield {
    /// Every place starts with the sound.
    pub fn new() -> Yield {
        Yield { quiet: [HOLD_SECONDS + BACK_SECONDS; 4] }
    }

    /// `game` says which places the game drives now, `seconds` how long ago the previous call
    /// was. Returns the share of every place that is left to the sound, 0 to 1.
    pub fn step(&mut self, game: [bool; 4], seconds: f32) -> [f32; 4] {
        let seconds = if seconds.is_finite() { seconds.clamp(0.0, 1.0) } else { 0.0 };
        let mut share = [0.0; 4];
        for place in 0..4 {
            self.quiet[place] = if game[place] {
                0.0
            } else {
                (self.quiet[place] + seconds).min(HOLD_SECONDS + BACK_SECONDS)
            };
            share[place] = if game[place] {
                0.0
            } else {
                ((self.quiet[place] - HOLD_SECONDS) / BACK_SECONDS).clamp(0.0, 1.0)
            };
        }
        share
    }
}

/// What a motor can be told.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Takes {
    /// Only how strong: a weight on a motor that spins.
    Strength,
    /// A waveform: a coil that moves the way it is told.
    Waveform,
}

/// A motor, and which parts of the signal it stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Motor {
    /// Where it sits.
    pub at: Place,
    /// The places of the signal it is fed from. A motor that takes strength is given the
    /// strongest of them, one that takes a waveform plays them together.
    pub carries: &'static [Place],
    pub takes: Takes,
}

/// Below this strength a motor stays off.
const GATE: f32 = 0.06;
/// The weakest drive worth sending, in percent. Below it an eccentric motor does not turn
/// reliably. An assumption until it is measured on more controllers.
const WEAKEST: f32 = 20.0;
/// Drive moves in steps of this many percent, and only once it has moved by a whole step, so
/// that a steady signal does not turn into a stream of commands.
const STEP: f32 = 5.0;
/// A signal that stays is felt less and less: this much of what a grip did lately is taken
/// off what it does now. A new sound stands out, and no motor runs at full for minutes
/// because of music.
const FADE: f32 = 0.6;
/// How long "lately" is for the fade, in seconds.
const FADE_SECONDS: f32 = 2.0;
/// The share of full drive a motor may average over a longer time. Above it the motor is
/// turned down, and at `LOAD_LIMIT + LOAD_BAND` it is off.
const LOAD_LIMIT: f32 = 0.5;
const LOAD_BAND: f32 = 0.1;
/// How long "a longer time" is for the load, in seconds.
const LOAD_SECONDS: f32 = 30.0;

/// What the motors a controller really has are given.
///
/// A motor that takes strength is given percent. A motor that takes a waveform is given a
/// share of the waveform of every place it carries, and the percent only says how hard it
/// works, for a reader and for the load.
#[derive(Debug, Clone)]
pub struct Drive {
    motors: Vec<Motor>,
    /// The strongest drive allowed, in percent.
    most: f32,
    /// What each grip did lately.
    lately: [f32; SIDES],
    /// The average drive of every motor over a longer time, 0 to 1.
    load: Vec<f32>,
    percent: Vec<u8>,
    /// How much of the waveform of every place each motor plays, 0 to 1. Nothing for a motor
    /// that takes strength.
    shares: Vec<[f32; 4]>,
}

impl Drive {
    /// `most` is the strongest drive any motor is given, in percent.
    pub fn new(motors: Vec<Motor>, most: u8) -> Drive {
        let count = motors.len();
        Drive {
            motors,
            most: f32::from(most.min(100)),
            lately: [0.0; SIDES],
            load: vec![0.0; count],
            percent: vec![0; count],
            shares: vec![[0.0; 4]; count],
        }
    }

    /// The drive of every motor, in percent, `seconds` after the previous call.
    ///
    /// `share` is how much of every place is left to this signal, 0 to 1: see [`Yield`].
    ///
    /// `held` says whether the left and the right trigger are pressed, when the controller
    /// can tell. A trigger motor only speaks while its trigger is held, because that is when
    /// a finger is on it; otherwise the grip of that side takes its part.
    pub fn step(
        &mut self,
        strengths: [f32; 4],
        share: [f32; 4],
        held: Option<[bool; SIDES]>,
        seconds: f32,
    ) -> &[u8] {
        let seconds = if seconds.is_finite() { seconds.clamp(0.0, 1.0) } else { 0.0 };
        let mut now = strengths.map(|s| if s.is_finite() { s.clamp(0.0, 1.0) } else { 0.0 });
        // A share that is not a number leaves the place alone.
        let share = share.map(|s| if s.is_finite() { s.clamp(0.0, 1.0) } else { 0.0 });
        // How much of the waveform of every place is kept.
        let mut kept = share;

        // The fade looks at what the signal is, not at what is left of it, so that a sound
        // that was there all the time does not come back as new when the game lets go.
        let blend = 1.0 - (-seconds / FADE_SECONDS).exp();
        for side in 0..SIDES {
            let lately = self.lately[side];
            let whole = now[side];
            self.lately[side] += blend * (whole - lately);
            let faded = (whole - FADE * lately).max(0.0);
            if whole > 0.0 {
                kept[side] *= faded / whole;
            }
            now[side] = faded;
        }
        for place in 0..4 {
            now[place] *= share[place];
        }

        let mut moved = [false; SIDES];
        for (side, trigger) in [Place::LeftTrigger, Place::RightTrigger].into_iter().enumerate() {
            let has_motor = self.motors.iter().any(|motor| motor.at == trigger);
            if has_motor && held.is_some_and(|held| !held[side]) {
                now[side] = now[side].max(now[trigger.index()]);
                now[trigger.index()] = 0.0;
                moved[side] = true;
            }
        }

        let weakest = WEAKEST.min(self.most);
        let blend = 1.0 - (-seconds / LOAD_SECONDS).exp();
        for (i, motor) in self.motors.iter().enumerate() {
            let strength = motor.carries.iter().map(|place| now[place.index()]).fold(0.0, f32::max);
            let allowed = (1.0 - (self.load[i] - LOAD_LIMIT) / LOAD_BAND).clamp(0.0, 1.0);
            match motor.takes {
                Takes::Strength => {
                    let wanted =
                        if strength < GATE { 0.0 } else { weakest + (self.most - weakest) * strength };
                    let given = wanted * allowed;
                    self.load[i] += blend * (given / 100.0 - self.load[i]);

                    let before = f32::from(self.percent[i]);
                    self.percent[i] = if given < 1.0 {
                        0
                    } else if before > 0.0 && (given - before).abs() < STEP {
                        self.percent[i]
                    } else {
                        ((given / STEP).round() * STEP).clamp(1.0, self.most) as u8
                    };
                }
                Takes::Waveform => {
                    // A coil answers to the smallest signal, so there is no weakest drive
                    // and no gate: its waveform is simply turned down.
                    let given = self.most * strength * allowed;
                    self.load[i] += blend * (given / 100.0 - self.load[i]);
                    self.percent[i] = given.round().clamp(0.0, self.most) as u8;

                    let scale = self.most / 100.0 * allowed;
                    let mut shares = [0.0; 4];
                    for place in motor.carries {
                        let trigger_moved = place.index() >= SIDES && moved[place.index() - SIDES];
                        if !(trigger_moved && motor.at == *place) {
                            shares[place.index()] = kept[place.index()] * scale;
                        }
                    }
                    for side in 0..SIDES {
                        if moved[side] && motor.carries.contains(&Place::ALL[side]) {
                            shares[SIDES + side] = kept[SIDES + side] * scale;
                        }
                    }
                    self.shares[i] = shares;
                }
            }
        }
        &self.percent
    }

    /// For every motor that takes a waveform, in their order: how much of the waveform of
    /// every place it plays now, 0 to 1. This is what [`Mix::set`] is given.
    pub fn shares(&self) -> Vec<[f32; 4]> {
        self.motors
            .iter()
            .zip(&self.shares)
            .filter(|(motor, _)| motor.takes == Takes::Waveform)
            .map(|(_, shares)| *shares)
            .collect()
    }

    /// Forget what was sent, after the motors were switched off from outside.
    pub fn rest(&mut self) {
        self.percent.fill(0);
        self.shares.fill([0.0; 4]);
    }
}

/// How long a change of share takes, in milliseconds. A share that jumped would be heard
/// and felt as a click.
const GLIDE_MS: f32 = 10.0;
/// The pitch at which a coil shows a sudden sound, in hertz. The sudden part of a sound is
/// mostly too high to be felt, so a coil plays its outline at a pitch a hand feels well. An
/// assumption until it is tried on a controller.
const TICK_HZ: f32 = 180.0;
/// How the outline of a sudden sound is followed: rise and fall in milliseconds.
const TICK_MS: (f32, f32) = (0.5, 15.0);

/// The waveforms of the signal, put together for the motors that follow one.
///
/// The low end is played as it is, so a coil moves the way the sound does. A sudden sound
/// is played as a short tick with the outline of the sound.
///
/// What is far below the loudest lately is not played at all, as for a motor that takes
/// strength: a coil has no weakest drive, and would hum along with every voice otherwise.
///
/// [`Mix::push`] runs for every sample, so it only multiplies and adds.
#[derive(Debug, Clone)]
pub struct Mix {
    /// What every motor plays of every place: where it is going and where it is.
    wanted: Vec<[f32; 4]>,
    shares: Vec<[f32; 4]>,
    glide: f32,
    /// No sample is ever beyond this.
    ceiling: f32,
    /// The outline of the waveform of every place.
    outline: [Follower; 4],
    /// An outline below this share of full strength is nothing, and from twice this on it
    /// is all there.
    floor: f32,
    /// The tick as a point going round a circle, and how far it goes with every sample.
    tick: (f32, f32),
    turn: (f32, f32),
}

impl Mix {
    /// `motors` is how many motors take a waveform, `most` the strongest drive in percent
    /// and `rate` the number of samples in a second.
    pub fn new(motors: usize, most: u8, rate: u32) -> Mix {
        let rate = rate as f32;
        let (sin, cos) = (std::f32::consts::TAU * TICK_HZ / rate).sin_cos();
        Mix {
            wanted: vec![[0.0; 4]; motors],
            shares: vec![[0.0; 4]; motors],
            glide: 1.0 - (-1000.0 / (rate * GLIDE_MS)).exp(),
            ceiling: f32::from(most.min(100)) / 100.0,
            outline: [
                Follower::new(rate, GRIP_MS),
                Follower::new(rate, GRIP_MS),
                Follower::new(rate, TICK_MS),
                Follower::new(rate, TICK_MS),
            ],
            floor: 10f32.powf(-RANGE_DB / 20.0),
            tick: (1.0, 0.0),
            turn: (cos, sin),
        }
    }

    /// How many motors this mixes for.
    pub fn motors(&self) -> usize {
        self.wanted.len()
    }

    /// What every motor plays of every place from now on: [`Drive::shares`]. Motors that
    /// are not named play nothing.
    pub fn set(&mut self, shares: &[[f32; 4]]) {
        for (i, wanted) in self.wanted.iter_mut().enumerate() {
            let given = shares.get(i).copied().unwrap_or([0.0; 4]);
            *wanted = given.map(|share| if share.is_finite() { share.clamp(0.0, 1.0) } else { 0.0 });
        }
    }

    /// One instant of the signal in, one sample for every motor out, added to `out`.
    ///
    /// `full` is the level that counts as full strength, for the grips and for the triggers:
    /// [`Strengths::full`].
    pub fn push(&mut self, frame: Frame, full: [f32; 2], out: &mut Vec<f32>) {
        // The tick goes round, and is pulled back to the circle so that it never grows.
        let (x, y) = self.tick;
        let (x, y) = (x * self.turn.0 - y * self.turn.1, x * self.turn.1 + y * self.turn.0);
        let pull = 1.5 - 0.5 * (x * x + y * y);
        self.tick = (x * pull, y * pull);

        let mut parts = [0.0f32; 4];
        for place in 0..4 {
            let sample = if frame[place].is_finite() { frame[place] } else { 0.0 };
            let level = sample / full[place / SIDES].max(f32::MIN_POSITIVE);
            let outline = self.outline[place].run(level.abs().min(LOUDEST_SAMPLE));
            let there = ((outline - self.floor) / self.floor).clamp(0.0, 1.0);
            parts[place] = there * if place < SIDES { level } else { outline * self.tick.1 };
        }
        for (shares, wanted) in self.shares.iter_mut().zip(&self.wanted) {
            let mut sample = 0.0;
            for place in 0..4 {
                shares[place] += self.glide * (wanted[place] - shares[place]);
                sample += shares[place] * parts[place];
            }
            out.push(if sample.is_finite() { sample.clamp(-self.ceiling, self.ceiling) } else { 0.0 });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    const RATE: u32 = 48_000;
    /// Samples in one tick of 50 ms, the pace at which motors are told their strength.
    const TICK: usize = 2_400;

    fn samples(seconds: f32) -> usize {
        (seconds * RATE as f32) as usize
    }

    fn silence(seconds: f32) -> Vec<f32> {
        vec![0.0; samples(seconds)]
    }

    fn tone(hz: f32, level: f32, seconds: f32) -> Vec<f32> {
        (0..samples(seconds)).map(|i| level * (TAU * hz * i as f32 / RATE as f32).sin()).collect()
    }

    /// A sound that is there at once and dies away, like a shot or a hit.
    fn hit(hz: f32, level: f32) -> Vec<f32> {
        let mut sound = tone(hz, level, 0.25);
        for (i, sample) in sound.iter_mut().enumerate() {
            *sample *= (-(i as f32) / RATE as f32 / 0.02).exp();
        }
        sound
    }

    /// A sound that takes `rise` seconds to arrive, like a voice.
    fn swell(hz: f32, level: f32, rise: f32, seconds: f32) -> Vec<f32> {
        let mut sound = tone(hz, level, seconds);
        for (i, sample) in sound.iter_mut().enumerate() {
            *sample *= (i as f32 / RATE as f32 / rise).min(1.0);
        }
        sound
    }

    fn joined(parts: &[Vec<f32>]) -> Vec<f32> {
        parts.concat()
    }

    fn both(sound: &[f32]) -> Vec<(f32, f32)> {
        sound.iter().map(|&s| (s, s)).collect()
    }

    fn left_only(sound: &[f32]) -> Vec<(f32, f32)> {
        sound.iter().map(|&s| (s, 0.0)).collect()
    }

    /// Run sound through the chain and collect the strengths of every tick.
    fn ticks_of(sound: &[(f32, f32)]) -> Vec<[f32; 4]> {
        let mut from = FromSound::new(RATE);
        let mut strengths = Strengths::new(RATE);
        let mut ticks = Vec::new();
        for (i, &(left, right)) in sound.iter().enumerate() {
            strengths.push(from.push(left, right));
            if (i + 1) % TICK == 0 {
                ticks.push(strengths.take());
            }
        }
        ticks
    }

    fn highest(ticks: &[[f32; 4]], place: Place) -> f32 {
        ticks.iter().map(|tick| tick[place.index()]).fold(0.0, f32::max)
    }

    #[test]
    fn places_have_ids_and_an_order() {
        for (i, place) in Place::ALL.into_iter().enumerate() {
            assert_eq!(place.index(), i);
            assert_eq!(Place::from_id(place.id()), Some(place));
        }
        assert_eq!(Place::from_id("elbow"), None);
    }

    #[test]
    fn silence_is_nothing() {
        let ticks = ticks_of(&both(&silence(1.0)));
        assert_eq!(ticks.len(), 20);
        assert!(ticks.iter().all(|tick| *tick == [0.0; 4]), "{ticks:?}");
    }

    #[test]
    fn the_low_end_goes_to_the_grips() {
        let ticks = ticks_of(&both(&tone(60.0, 0.5, 0.6)));
        assert!(highest(&ticks, Place::LeftGrip) > 0.9, "{ticks:?}");
        assert!(highest(&ticks, Place::RightGrip) > 0.9, "{ticks:?}");
        assert_eq!(highest(&ticks, Place::LeftTrigger), 0.0, "{ticks:?}");
        assert_eq!(highest(&ticks, Place::RightTrigger), 0.0, "{ticks:?}");
    }

    #[test]
    fn a_sudden_sound_goes_to_the_triggers() {
        let ticks = ticks_of(&both(&joined(&[silence(0.2), hit(2_000.0, 0.6)])));
        assert!(highest(&ticks, Place::LeftTrigger) > 0.8, "{ticks:?}");
        assert!(highest(&ticks, Place::RightTrigger) > 0.8, "{ticks:?}");
        assert!(highest(&ticks, Place::LeftGrip) < 0.1, "{ticks:?}");
        // The burst is over when the sound is: nothing is left a quarter of a second later.
        assert_eq!(ticks.last().unwrap()[Place::LeftTrigger.index()], 0.0, "{ticks:?}");
    }

    #[test]
    fn a_sound_that_swells_is_not_sudden() {
        let sudden = highest(&ticks_of(&both(&hit(1_000.0, 0.6))), Place::LeftTrigger);
        let swelling = highest(&ticks_of(&both(&swell(1_000.0, 0.6, 0.05, 0.5))), Place::LeftTrigger);
        assert!(sudden > 0.8, "{sudden}");
        assert!(swelling < sudden / 3.0, "swelling {swelling}, sudden {sudden}");
        // At the level of a voice even a quicker rise is nothing at all.
        let voice = highest(&ticks_of(&both(&swell(1_000.0, 0.1, 0.02, 0.5))), Place::LeftTrigger);
        assert_eq!(voice, 0.0);
    }

    #[test]
    fn the_pitch_of_a_voice_does_not_reach_the_grips() {
        let ticks = ticks_of(&both(&swell(150.0, 0.1, 0.02, 1.0)));
        assert_eq!(highest(&ticks, Place::LeftGrip), 0.0, "{ticks:?}");
        // The same level an octave and a half lower does.
        let ticks = ticks_of(&both(&swell(55.0, 0.1, 0.02, 1.0)));
        assert!(highest(&ticks, Place::LeftGrip) > 0.5, "{ticks:?}");
    }

    #[test]
    fn a_sound_that_stays_is_only_sudden_at_its_start() {
        let ticks = ticks_of(&both(&tone(1_000.0, 0.6, 1.0)));
        assert!(ticks[0][Place::LeftTrigger.index()] > 0.5, "{ticks:?}");
        assert!(ticks[6..].iter().all(|tick| tick[Place::LeftTrigger.index()] == 0.0), "{ticks:?}");
    }

    #[test]
    fn left_stays_left() {
        let ticks = ticks_of(&left_only(&tone(60.0, 0.5, 0.6)));
        assert!(highest(&ticks, Place::LeftGrip) > 0.9, "{ticks:?}");
        assert_eq!(highest(&ticks, Place::RightGrip), 0.0, "{ticks:?}");
        let ticks = ticks_of(&left_only(&hit(2_000.0, 0.6)));
        assert!(highest(&ticks, Place::LeftTrigger) > 0.8, "{ticks:?}");
        assert_eq!(highest(&ticks, Place::RightTrigger), 0.0, "{ticks:?}");
    }

    #[test]
    fn full_strength_is_the_loudest_sound_lately() {
        let quiet = tone(60.0, 0.2, 0.4);
        // On its own the quiet sound is full strength.
        assert!(highest(&ticks_of(&both(&quiet)), Place::LeftGrip) > 0.9);
        // A second after a sound four times as loud it is not.
        let ticks = ticks_of(&both(&joined(&[tone(60.0, 0.8, 0.4), silence(0.6), quiet])));
        let after = highest(&ticks[20..], Place::LeftGrip);
        assert!((0.3..0.5).contains(&after), "{after}");
    }

    #[test]
    fn a_whisper_is_not_turned_up() {
        let ticks = ticks_of(&both(&tone(60.0, 0.01, 1.0)));
        assert_eq!(highest(&ticks, Place::LeftGrip), 0.0, "{ticks:?}");
    }

    #[test]
    fn a_long_quiet_scene_is_not_turned_up_either() {
        // A thousand samples a second is enough to count time, and keeps two minutes short.
        let mut strengths = Strengths::new(1_000);
        let mut last = [1.0; 4];
        for _ in 0..2_400 {
            for _ in 0..50 {
                strengths.push([0.01; 4]);
            }
            last = strengths.take();
        }
        assert_eq!(last, [0.0; 4]);
        // What counts as full strength did come back down to its floor after a loud moment.
        let mut strengths = Strengths::new(1_000);
        for _ in 0..100 {
            strengths.push([1.0; 4]);
        }
        for _ in 0..120_000 {
            strengths.push([0.0; 4]);
        }
        strengths.take();
        for _ in 0..100 {
            strengths.push([0.1, 0.1, 0.2, 0.2]);
        }
        let after = strengths.take();
        assert!(after.iter().all(|s| (0.7..0.95).contains(s)), "{after:?}");
    }

    #[test]
    fn samples_that_are_not_numbers_do_no_harm() {
        let mut sound = both(&tone(60.0, 0.5, 0.6));
        sound[10] = (f32::NAN, f32::INFINITY);
        sound[11] = (f32::NEG_INFINITY, 1.0e30);
        let ticks = ticks_of(&sound);
        assert!(ticks.iter().flatten().all(|s| s.is_finite() && (0.0..=1.0).contains(s)), "{ticks:?}");
        assert!(ticks.last().unwrap()[Place::LeftGrip.index()] > 0.8, "{ticks:?}");

        let mut strengths = Strengths::new(RATE);
        strengths.push([f32::NAN, f32::INFINITY, -f32::INFINITY, 0.5]);
        assert!(strengths.take().iter().all(|s| s.is_finite()));
    }

    const FOUR: [Motor; 4] = [
        Motor { at: Place::LeftGrip, carries: &[Place::LeftGrip], takes: Takes::Strength },
        Motor { at: Place::RightGrip, carries: &[Place::RightGrip], takes: Takes::Strength },
        Motor { at: Place::LeftTrigger, carries: &[Place::LeftTrigger], takes: Takes::Strength },
        Motor { at: Place::RightTrigger, carries: &[Place::RightTrigger], takes: Takes::Strength },
    ];

    /// The two motors every controller has: a heavy one and a light one, neither at a trigger.
    const PAIR: [Motor; 2] = [
        Motor { at: Place::LeftGrip, carries: &[Place::LeftGrip, Place::RightGrip], takes: Takes::Strength },
        Motor {
            at: Place::RightGrip,
            carries: &[Place::LeftTrigger, Place::RightTrigger],
            takes: Takes::Strength,
        },
    ];

    const DT: f32 = 0.05;
    /// Every place is left to the sound.
    const WHOLE: [f32; 4] = [1.0; 4];

    #[test]
    fn every_motor_gets_its_own_place() {
        for (i, place) in Place::ALL.into_iter().enumerate() {
            let mut drive = Drive::new(FOUR.to_vec(), 80);
            let mut strengths = [0.0; 4];
            strengths[place.index()] = 1.0;
            let mut expected = [0; 4];
            expected[i] = 80;
            assert_eq!(drive.step(strengths, WHOLE, None, DT), expected);
        }
    }

    #[test]
    fn two_motors_share_the_signal_by_kind() {
        let mut drive = Drive::new(PAIR.to_vec(), 80);
        assert_eq!(
            drive.step([0.0, 1.0, 0.0, 0.0], WHOLE, None, DT),
            [80, 0],
            "the low end is for the heavy motor"
        );
        let mut drive = Drive::new(PAIR.to_vec(), 80);
        assert_eq!(
            drive.step([0.0, 0.0, 1.0, 0.0], WHOLE, None, DT),
            [0, 80],
            "a sudden sound is for the light one"
        );
        // Neither motor is at a trigger, so it does not matter whether a trigger is held.
        let mut drive = Drive::new(PAIR.to_vec(), 80);
        assert_eq!(drive.step([0.0, 0.0, 0.0, 1.0], WHOLE, Some([false, false]), DT), [0, 80]);
    }

    #[test]
    fn a_trigger_motor_only_speaks_while_its_trigger_is_held() {
        let burst = [0.0, 0.0, 0.0, 1.0];
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step(burst, WHOLE, Some([false, true]), DT), [0, 0, 0, 80]);
        // Not held: the grip of the same side takes its part.
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step(burst, WHOLE, Some([true, false]), DT), [0, 80, 0, 0]);
        // A controller that cannot tell lets the trigger speak.
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step(burst, WHOLE, None, DT), [0, 0, 0, 80]);
    }

    #[test]
    fn weak_strengths_are_off_or_enough_to_turn_a_motor() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step([0.0, 0.0, 0.05, 0.0], WHOLE, None, DT), [0, 0, 0, 0]);
        assert_eq!(drive.step([0.0, 0.0, 0.1, 0.0], WHOLE, None, DT), [0, 0, 25, 0]);
        assert_eq!(drive.step([0.0, 0.0, 0.5, 0.0], WHOLE, None, DT), [0, 0, 50, 0]);
        assert_eq!(drive.step([0.0, 0.0, 0.0, 0.0], WHOLE, None, DT), [0, 0, 0, 0]);
    }

    #[test]
    fn nothing_is_ever_stronger_than_allowed() {
        // Limits between two steps too: rounding to a step must not carry a drive over them.
        for most in [10, 35, 58, 60, 72, 73, 88, 100, 250] {
            let mut drive = Drive::new(FOUR.to_vec(), most);
            for strength in [0.0, 0.07, 0.3, 1.0, 2.0, -1.0, f32::NAN, f32::INFINITY] {
                for held in [None, Some([false, false]), Some([true, true])] {
                    for seconds in [0.0, DT, 5.0, f32::NAN] {
                        let percent = drive.step([strength; 4], WHOLE, held, seconds).to_vec();
                        assert!(percent.iter().all(|&p| p <= most.min(100)), "{most}: {percent:?}");
                    }
                }
            }
        }
        let mut drive = Drive::new(FOUR.to_vec(), 10);
        assert_eq!(drive.step([1.0; 4], WHOLE, None, DT), [10; 4]);
    }

    #[test]
    fn a_strength_that_is_not_a_number_leaves_no_trace() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            drive.step([bad; 4], WHOLE, None, DT);
            // Neither does a pause between two steps that is not a number.
            drive.step([0.5; 4], WHOLE, None, bad);
        }
        for _ in 0..400 {
            drive.step([0.0; 4], WHOLE, None, DT);
        }
        assert_eq!(drive.step([1.0; 4], WHOLE, None, DT), [80; 4]);
    }

    #[test]
    fn a_signal_that_stays_fades() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT)[0], 80);
        let mut last = 0;
        for _ in 0..200 {
            last = drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT)[0];
        }
        assert!((40..=50).contains(&last), "{last}");
        // After a pause a new sound is full strength again.
        for _ in 0..200 {
            drive.step([0.0; 4], WHOLE, None, DT);
        }
        assert_eq!(drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT)[0], 80);
    }

    #[test]
    fn a_motor_that_never_rests_is_turned_down() {
        let mut drive = Drive::new(FOUR.to_vec(), 100);
        let burst = [0.0, 0.0, 0.0, 1.0];
        assert_eq!(drive.step(burst, WHOLE, None, DT)[3], 100);
        let mut sum = 0.0;
        for tick in 0..6_000 {
            let percent = drive.step(burst, WHOLE, None, DT)[3];
            if tick >= 4_800 {
                sum += f32::from(percent);
            }
        }
        let average = sum / 1_200.0;
        assert!((40.0..=60.0).contains(&average), "{average}");
    }

    #[test]
    fn a_steady_signal_is_not_a_stream_of_changes() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        let mut seen = Vec::new();
        for tick in 0..100 {
            let wobble = [0.50, 0.53, 0.47, 0.51][tick % 4];
            seen.push(drive.step([0.0, 0.0, wobble, 0.0], WHOLE, None, DT)[2]);
        }
        seen.dedup();
        assert_eq!(seen, [50]);
    }

    #[test]
    fn rest_forgets_what_was_sent() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        drive.step([0.0, 0.0, 0.5, 0.0], WHOLE, None, DT);
        drive.rest();
        assert_eq!(drive.step([0.0, 0.0, 0.52, 0.0], WHOLE, None, DT), [0, 0, 50, 0]);
    }

    #[test]
    fn the_sound_has_every_place_until_the_game_takes_one() {
        let mut places = Yield::new();
        assert_eq!(places.step([false; 4], DT), [1.0; 4]);
        assert_eq!(places.step([true, false, false, false], DT), [0.0, 1.0, 1.0, 1.0]);
        assert_eq!(places.step([true, false, false, true], DT), [0.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn the_sound_waits_and_then_comes_back_slowly() {
        let mut places = Yield::new();
        places.step([true; 4], DT);
        let seen: Vec<f32> = (0..20).map(|_| places.step([false; 4], DT)[0]).collect();
        assert!(seen[..5].iter().all(|&share| share == 0.0), "it waits first: {seen:?}");
        assert!(seen[9] > 0.2 && seen[9] < 0.8, "then it is on its way back: {seen:?}");
        assert!(seen.windows(2).all(|pair| pair[1] >= pair[0]), "and never steps back: {seen:?}");
        assert_eq!(seen[19], 1.0, "after a second it is all there: {seen:?}");
    }

    #[test]
    fn short_gaps_in_the_rumble_of_a_game_stay_with_the_game() {
        let mut places = Yield::new();
        for _ in 0..10 {
            for _ in 0..2 {
                assert_eq!(places.step([true; 4], DT), [0.0; 4]);
            }
            for _ in 0..4 {
                assert_eq!(places.step([false; 4], DT), [0.0; 4]);
            }
        }
    }

    #[test]
    fn a_pause_that_is_not_a_number_does_not_bring_the_sound_back() {
        let mut places = Yield::new();
        places.step([true; 4], DT);
        for bad in [f32::NAN, f32::INFINITY, -1.0] {
            for _ in 0..100 {
                let share = places.step([false; 4], bad);
                assert!(share.iter().all(|&s| s == 0.0 || bad == f32::INFINITY), "{bad}: {share:?}");
                assert!(share.iter().all(|s| (0.0..=1.0).contains(s)), "{bad}: {share:?}");
            }
            places.step([true; 4], DT);
        }
    }

    /// Two coils in the grips, as on a controller whose triggers have no motor of their own.
    const COILS: [Motor; 2] = [
        Motor {
            at: Place::LeftGrip,
            carries: &[Place::LeftGrip, Place::LeftTrigger],
            takes: Takes::Waveform,
        },
        Motor {
            at: Place::RightGrip,
            carries: &[Place::RightGrip, Place::RightTrigger],
            takes: Takes::Waveform,
        },
    ];

    /// A coil at every place.
    const FOUR_COILS: [Motor; 4] = [
        Motor { at: Place::LeftGrip, carries: &[Place::LeftGrip], takes: Takes::Waveform },
        Motor { at: Place::RightGrip, carries: &[Place::RightGrip], takes: Takes::Waveform },
        Motor { at: Place::LeftTrigger, carries: &[Place::LeftTrigger], takes: Takes::Waveform },
        Motor { at: Place::RightTrigger, carries: &[Place::RightTrigger], takes: Takes::Waveform },
    ];

    #[test]
    fn a_coil_is_given_a_share_of_the_waveform() {
        let mut drive = Drive::new(COILS.to_vec(), 80);
        assert_eq!(drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT), [80, 0]);
        // The share does not depend on how strong the signal is: the waveform says that.
        assert_eq!(drive.shares(), [[0.8, 0.0, 0.8, 0.0], [0.0, 0.8, 0.0, 0.8]]);
    }

    #[test]
    fn only_coils_have_shares() {
        let mut motors = FOUR.to_vec();
        motors.extend(COILS);
        let mut drive = Drive::new(motors, 80);
        assert_eq!(drive.step([1.0; 4], WHOLE, None, DT), [80, 80, 80, 80, 80, 80]);
        assert_eq!(drive.shares().len(), 2);
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        drive.step([1.0; 4], WHOLE, None, DT);
        assert!(drive.shares().is_empty());
    }

    #[test]
    fn a_coil_has_no_weakest_drive() {
        let mut drive = Drive::new(COILS.to_vec(), 80);
        assert_eq!(drive.step([0.05, 0.0, 0.0, 0.0], WHOLE, None, DT), [4, 0]);
        assert_eq!(drive.shares()[0][0], 0.8);
    }

    #[test]
    fn a_place_the_game_drives_is_left_alone() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step([1.0; 4], [0.0, 1.0, 1.0, 0.0], None, DT), [0, 80, 80, 0]);
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        assert_eq!(drive.step([1.0; 4], [0.5, 1.0, 1.0, 1.0], None, DT), [50, 80, 80, 80]);

        let mut drive = Drive::new(COILS.to_vec(), 80);
        assert_eq!(drive.step([1.0; 4], [0.0, 1.0, 1.0, 0.0], None, DT), [80, 80]);
        assert_eq!(drive.shares(), [[0.0, 0.0, 0.8, 0.0], [0.0, 0.8, 0.0, 0.0]]);
    }

    #[test]
    fn a_sound_that_was_there_all_along_does_not_come_back_as_new() {
        let mut drive = Drive::new(FOUR.to_vec(), 80);
        // The game holds the left grip for five seconds while the sound keeps going.
        for _ in 0..100 {
            assert_eq!(drive.step([1.0, 0.0, 0.0, 0.0], [0.0, 1.0, 1.0, 1.0], None, DT)[0], 0);
        }
        let back = drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT)[0];
        assert!((30..=50).contains(&back), "it comes back faded, not at 80: {back}");
    }

    #[test]
    fn a_coil_fades_with_a_signal_that_stays() {
        let mut drive = Drive::new(COILS.to_vec(), 80);
        for _ in 0..200 {
            drive.step([1.0, 0.0, 0.0, 0.0], WHOLE, None, DT);
        }
        let shares = drive.shares()[0];
        assert!((0.3..0.36).contains(&shares[0]), "the grip part fades: {shares:?}");
        assert_eq!(shares[2], 0.8, "the part of the trigger is short bursts and does not: {shares:?}");
        assert_eq!(drive.shares()[1], [0.0, 0.8, 0.0, 0.8], "the other side is not touched");
    }

    #[test]
    fn a_coil_that_never_rests_is_turned_down() {
        let mut drive = Drive::new(FOUR_COILS.to_vec(), 100);
        let burst = [0.0, 0.0, 0.0, 1.0];
        assert_eq!(drive.step(burst, WHOLE, None, DT)[3], 100);
        assert_eq!(drive.shares()[3][3], 1.0);
        for _ in 0..(120.0 / DT) as usize {
            drive.step(burst, WHOLE, None, DT);
        }
        let share = drive.shares()[3][3];
        assert!((0.45..0.6).contains(&share), "after two minutes without a rest: {share}");
        assert_eq!(drive.shares()[0][0], 1.0, "a coil that rested is not");
    }

    #[test]
    fn a_trigger_coil_only_speaks_while_its_trigger_is_held() {
        let burst = [0.0, 0.0, 0.0, 1.0];
        let mut drive = Drive::new(FOUR_COILS.to_vec(), 80);
        assert_eq!(drive.step(burst, WHOLE, Some([false, true]), DT), [0, 0, 0, 80]);
        assert_eq!(drive.shares()[1], [0.0, 0.8, 0.0, 0.0]);
        assert_eq!(drive.shares()[3], [0.0, 0.0, 0.0, 0.8]);

        let mut drive = Drive::new(FOUR_COILS.to_vec(), 80);
        assert_eq!(drive.step(burst, WHOLE, Some([true, false]), DT), [0, 80, 0, 0]);
        assert_eq!(drive.shares()[1], [0.0, 0.8, 0.0, 0.8], "the grip plays the part of its trigger");
        assert_eq!(drive.shares()[3], [0.0; 4], "and the trigger is still");
        assert_eq!(drive.shares()[0], [0.8, 0.0, 0.0, 0.0], "the other side keeps to itself");
    }

    #[test]
    fn no_share_is_ever_beyond_the_limit() {
        for most in [10u8, 55, 80, 100] {
            let limit = f32::from(most) / 100.0;
            for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, -3.0, 7.0, 0.5] {
                let mut drive = Drive::new(FOUR_COILS.to_vec(), most);
                for held in [None, Some([true, false]), Some([false, false])] {
                    for (strengths, share, seconds) in
                        [([bad; 4], WHOLE, DT), ([1.0; 4], [bad; 4], DT), ([1.0; 4], WHOLE, bad)]
                    {
                        let percent = drive.step(strengths, share, held, seconds).to_vec();
                        assert!(percent.iter().all(|&p| p <= most), "{most} {bad}: {percent:?}");
                        for shares in drive.shares() {
                            assert!(
                                shares.iter().all(|s| (0.0..=limit).contains(s)),
                                "{most} {bad}: {shares:?}"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn rest_forgets_the_shares_too() {
        let mut drive = Drive::new(COILS.to_vec(), 80);
        drive.step([1.0; 4], WHOLE, None, DT);
        drive.rest();
        assert_eq!(drive.shares(), [[0.0; 4]; 2]);
    }

    /// The level that is full strength in the tests of the mix.
    const FULL: [f32; 2] = [0.5, 0.5];

    /// What one coil is given when it plays `shares` of a signal.
    fn mixed(frames: &[Frame], shares: [f32; 4], most: u8) -> Vec<f32> {
        let mut mix = Mix::new(1, most, RATE);
        mix.set(&[shares]);
        let mut out = Vec::new();
        for &frame in frames {
            mix.push(frame, FULL, &mut out);
        }
        out
    }

    fn at(place: Place, waveform: &[f32]) -> Vec<Frame> {
        waveform
            .iter()
            .map(|&sample| {
                let mut frame = [0.0; 4];
                frame[place.index()] = sample;
                frame
            })
            .collect()
    }

    fn peak(waveform: &[f32]) -> f32 {
        waveform.iter().fold(0.0, |peak, sample| peak.max(sample.abs()))
    }

    /// How often a waveform changes sign in a second.
    fn crossings_a_second(waveform: &[f32]) -> f32 {
        let crossings = waveform.windows(2).filter(|pair| (pair[0] < 0.0) != (pair[1] < 0.0)).count();
        crossings as f32 * RATE as f32 / waveform.len() as f32
    }

    #[test]
    fn a_coil_follows_the_low_end_as_it_is() {
        let low = tone(55.0, 0.5, 0.5);
        let out = mixed(&at(Place::LeftGrip, &low), [0.8, 0.0, 0.0, 0.0], 80);
        assert_eq!(out.len(), low.len());
        // Once the share has arrived, every sample is the waveform itself, turned down.
        for i in samples(0.1)..low.len() {
            let wanted = 0.8 * low[i] / FULL[0];
            assert!((out[i] - wanted).abs() < 0.002, "sample {i}: {} for {wanted}", out[i]);
        }
    }

    #[test]
    fn a_coil_shows_a_sudden_sound_as_a_tick() {
        // Twenty milliseconds of a pitch far too high to feel, then nothing.
        let burst = joined(&[tone(2_000.0, 0.5, 0.02), silence(0.3)]);
        let out = mixed(&at(Place::RightTrigger, &burst), [0.0, 0.0, 0.0, 0.8], 80);
        let during = &out[..samples(0.05)];
        assert!(peak(during) > 0.5 && peak(during) <= 0.8, "peak {}", peak(during));
        let pitch = crossings_a_second(during) / 2.0;
        assert!((150.0..210.0).contains(&pitch), "it is felt at {pitch} Hz, not heard at 2000");
        assert!(peak(&out[samples(0.15)..]) < 0.001, "and it is short: {}", peak(&out[samples(0.15)..]));
    }

    #[test]
    fn nothing_is_played_without_a_share() {
        let loud = tone(55.0, 0.5, 0.2);
        for place in Place::ALL {
            assert_eq!(peak(&mixed(&at(place, &loud), [0.0; 4], 80)), 0.0, "{place:?}");
        }
        // A share of one place does not let another place through.
        assert_eq!(peak(&mixed(&at(Place::RightGrip, &loud), [0.8, 0.0, 0.8, 0.8], 80)), 0.0);
    }

    #[test]
    fn every_coil_gets_its_own_mix() {
        let low = tone(55.0, 0.5, 0.2);
        let mut mix = Mix::new(2, 80, RATE);
        assert_eq!(mix.motors(), 2);
        mix.set(&[[0.8, 0.0, 0.0, 0.0], [0.0, 0.8, 0.0, 0.0]]);
        let mut out = Vec::new();
        for frame in at(Place::LeftGrip, &low) {
            mix.push(frame, FULL, &mut out);
        }
        assert_eq!(out.len(), 2 * low.len(), "one sample for every coil at every instant");
        let left: Vec<f32> = out.iter().step_by(2).copied().collect();
        let right: Vec<f32> = out.iter().skip(1).step_by(2).copied().collect();
        assert!(peak(&left) > 0.7, "{}", peak(&left));
        assert_eq!(peak(&right), 0.0);
        // A coil that is not named any more goes quiet.
        mix.set(&[]);
        out.clear();
        for frame in at(Place::LeftGrip, &tone(55.0, 0.5, 0.3)) {
            mix.push(frame, FULL, &mut out);
        }
        assert!(peak(&out[out.len() - 2 * samples(0.1)..]) < 0.001);
    }

    #[test]
    fn a_change_of_share_is_a_glide() {
        let steady = vec![FULL[0]; samples(0.2)];
        let out = mixed(&at(Place::LeftGrip, &steady), [1.0, 0.0, 0.0, 0.0], 100);
        let step = out.windows(2).map(|pair| (pair[1] - pair[0]).abs()).fold(0.0, f32::max);
        assert!(out[0] < 0.01 && step < 0.01, "first {} largest step {step}", out[0]);
        assert!(out[samples(0.1)] > 0.99, "it arrives: {}", out[samples(0.1)]);
    }

    #[test]
    fn no_sample_is_ever_beyond_the_limit() {
        let wild = [0.0, 1.0, -1.0, 1.0e9, -1.0e9, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1.0e-30];
        for most in [10u8, 50, 80, 100] {
            let limit = f32::from(most) / 100.0;
            for full in [FULL, [0.0, 0.0], [f32::NAN, f32::NAN], [f32::INFINITY, -1.0]] {
                let mut mix = Mix::new(2, most, RATE);
                mix.set(&[[1.0; 4], [f32::NAN, 9.0, -9.0, f32::INFINITY]]);
                let mut out = Vec::new();
                for round in 0..2_000 {
                    let pick = |shift: usize| wild[(round + shift) % wild.len()];
                    mix.push([pick(0), pick(2), pick(5), pick(7)], full, &mut out);
                }
                assert!(
                    out.iter().all(|sample| sample.is_finite() && sample.abs() <= limit),
                    "{most} {full:?}"
                );
                // And it still works afterwards.
                out.clear();
                mix.set(&[[1.0; 4], [1.0; 4]]);
                for frame in at(Place::LeftGrip, &tone(55.0, 0.5, 0.2)) {
                    mix.push(frame, FULL, &mut out);
                }
                assert!(peak(&out[samples(0.1)..]) > 0.9 * limit, "{most} {full:?}: {}", peak(&out));
            }
        }
    }

    #[test]
    fn the_tick_keeps_its_size() {
        let mut mix = Mix::new(1, 80, RATE);
        let mut out = Vec::new();
        // Ten minutes of samples.
        for _ in 0..600 * RATE as usize / 100 {
            for _ in 0..100 {
                mix.push([0.0; 4], FULL, &mut out);
            }
            out.clear();
        }
        let size = (mix.tick.0 * mix.tick.0 + mix.tick.1 * mix.tick.1).sqrt();
        assert!((size - 1.0).abs() < 0.001, "{size}");
    }

    /// Sound all the way to what one coil in the left grip is given.
    fn coil_of(sound: &[(f32, f32)]) -> Vec<f32> {
        let mut from = FromSound::new(RATE);
        let mut strengths = Strengths::new(RATE);
        let mut drive = Drive::new(COILS.to_vec(), 80);
        let mut mix = Mix::new(2, 80, RATE);
        let mut out = Vec::new();
        for (i, &(left, right)) in sound.iter().enumerate() {
            let frame = from.push(left, right);
            strengths.push(frame);
            mix.push(frame, strengths.full(), &mut out);
            if (i + 1) % TICK == 0 {
                drive.step(strengths.take(), WHOLE, None, DT);
                mix.set(&drive.shares());
            }
        }
        out.iter().step_by(2).copied().collect()
    }

    #[test]
    fn a_thump_in_the_sound_moves_a_coil_at_its_own_pitch() {
        let sound = joined(&[silence(0.2), hit(55.0, 0.7), silence(0.2)]);
        let out = coil_of(&both(&sound));
        let thump = &out[samples(0.2)..samples(0.3)];
        assert!(peak(thump) > 0.4 && peak(thump) <= 0.8, "peak {}", peak(thump));
        let pitch = crossings_a_second(thump) / 2.0;
        assert!((40.0..75.0).contains(&pitch), "{pitch} Hz");
        assert!(peak(&out[..samples(0.2)]) < 0.001, "nothing before it");
    }

    #[test]
    fn a_voice_does_not_move_a_coil() {
        let sound = joined(&[silence(0.2), swell(220.0, 0.3, 0.08, 1.0)]);
        let out = coil_of(&both(&sound));
        assert_eq!(peak(&out), 0.0);
    }

    #[test]
    fn what_is_far_below_the_loudest_is_not_played() {
        // 26 dB under full strength, and 10 dB under it.
        let faint = mixed(&at(Place::LeftGrip, &tone(55.0, 0.025, 0.3)), [0.8, 0.0, 0.0, 0.0], 80);
        assert_eq!(peak(&faint), 0.0);
        let clear = mixed(&at(Place::LeftGrip, &tone(55.0, 0.158, 0.3)), [0.8, 0.0, 0.0, 0.0], 80);
        assert!((peak(&clear) - 0.8 * 0.316).abs() < 0.01, "{}", peak(&clear));
    }
}
