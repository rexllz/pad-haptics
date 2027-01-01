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
//! - [`Level`] brings what a game plays to one level, however loud the game is set.
//! - [`FromSound`] makes the signal from what a game plays, the one source every game has.
//! - [`Familiar`] tells it which part of the sound is music, by what repeats.
//! - [`Strikes`] tells it what is struck and what is held, a drum or a shot from a note.
//! - [`Texture`] tells it what goes on and can be felt all the same, a fire or rain, and
//!   [`Remembered`] keeps what was said of a sound for the next time it plays.
//! - [`Strengths`] reduces the signal to "how strong" for motors that know nothing else.
//! - [`Answer`] makes what follows a press of a button stronger than the rest.
//! - [`Yield`] leaves a place to the game while the game itself drives it.
//! - [`Drive`] decides what the motors a controller really has are given: percent for a
//!   motor that only knows "how strong", and a share of the waveform for one that follows it.
//! - [`Mix`] puts the waveforms together for the motors that follow one.
//!
//! Nothing here touches a device or a clock, so all of it is tested with numbers.

#![forbid(unsafe_code)]

mod beeps;
mod familiar;
mod strikes;
mod texture;

pub use familiar::Familiar;
pub use strikes::Strikes;
pub use texture::{Remembered, SHAPE_RANGES, Shape, Texture};

use std::collections::VecDeque;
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
/// How much of a sound that goes on reaches the grips, as a share of its waveform above the
/// low end: enough to be felt, and well under a hit.
const TEXTURE: f32 = 0.5;
/// The same for a beep of an even row, which is meant to be noticed.
const BEEP: f32 = 0.8;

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

    /// The waveform for the grip and the waveform for the trigger of this side, and all of
    /// the upper band, which the trigger gets the sudden starts of.
    fn run(&mut self, sample: f32) -> (f32, f32, f32) {
        // One sample that is not a number would stay in a filter for ever.
        let x =
            if sample.is_finite() { f64::from(sample.clamp(-LOUDEST_SAMPLE, LOUDEST_SAMPLE)) } else { 0.0 };
        let body = self.body.run(self.drift.run(x)) as f32;
        let upper = self.edge.run(x) as f32;
        let now = self.now.run(upper.abs());
        let before = self.before.run(upper.abs());
        let open = if now > QUIET { (1.0 - SUDDEN * before / now).clamp(0.0, 1.0) } else { 0.0 };
        (body, upper * open, upper)
    }
}

/// The most a quiet sound is turned up, in decibels.
const MOST_BOOST_DB: f64 = 40.0;
/// How fast the loudest moment is forgotten: 3 dB in a minute. A quiet scene lasts minutes
/// and must stay quiet, while a game that was turned down has to be followed in the end.
const LEVEL_FORGET_DB_PER_SECOND: f64 = 0.05;

/// One level for every game.
///
/// How loud a game plays is a setting: its own volume, and the volume it has in the mixer.
/// What is felt must not depend on it. So the loudest moment lately is brought to full
/// scale and everything else with it, which keeps what is soft and what is loud within a
/// game as it is. Every later step can then compare with fixed levels.
///
/// A louder moment is known a little ahead, so that it comes out whole and not pressed
/// flat while it rises: the sound comes [`Level::ahead`] samples late. A quieter time is
/// followed slowly. Nothing is turned up by more than [`MOST_BOOST_DB`], so that the noise
/// of a silent scene stays noise.
#[derive(Debug, Clone)]
pub struct Level {
    /// The loudest sample lately, never less than what the most boost allows for.
    top: f64,
    /// What `top` is multiplied by with every sample.
    forget: f64,
    /// Sound that waits until what follows it is known.
    held: VecDeque<(f32, f32)>,
}

impl Level {
    pub fn new(rate: u32) -> Level {
        Level {
            top: Level::lowest_top(),
            forget: 10f64.powf(-LEVEL_FORGET_DB_PER_SECOND / 20.0 / f64::from(rate)),
            held: vec![(0.0, 0.0); Level::ahead(rate)].into(),
        }
    }

    /// How many samples late the sound comes out: 10 ms, a quarter of the slowest wave a
    /// hand can feel.
    pub fn ahead(rate: u32) -> usize {
        (rate / 100) as usize
    }

    fn lowest_top() -> f64 {
        10f64.powf(-MOST_BOOST_DB / 20.0)
    }

    /// One sample of stereo sound in, an earlier one at the one level out.
    pub fn push(&mut self, left: f32, right: f32) -> (f32, f32) {
        let loud = left.abs().max(right.abs());
        let loud = if loud.is_finite() { f64::from(loud.min(LOUDEST_SAMPLE)) } else { 0.0 };
        self.top = (self.top * self.forget).max(Level::lowest_top()).max(loud);
        self.held.push_back((left, right));
        let (left, right) = self.held.pop_front().unwrap_or_default();
        let gain = self.gain();
        (left * gain, right * gain)
    }

    /// Forget the sound that still waits: it belongs to something that is over.
    pub fn rest(&mut self) {
        self.held.iter_mut().for_each(|sample| *sample = (0.0, 0.0));
    }

    /// What every sample is multiplied by right now.
    pub fn gain(&self) -> f32 {
        (1.0 / self.top) as f32
    }
}

/// How loud the sound was over some stretch of time, and how much of it became signal: the
/// highest level of each, 0 to 1 of full scale. It is what a record needs to tell why a
/// sound was or was not felt, and it holds nothing a sound could be made from again.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Heard {
    /// The low end, which shakes a body.
    pub low: f32,
    /// What of it went on to the grips.
    pub low_kept: f32,
    /// Everything above, which is heard more than felt.
    pub high: f32,
    /// What of it went on to the triggers: the sudden starts.
    pub high_kept: f32,
    /// What of it went on to the grips, as a sound that goes on.
    pub texture: f32,
    /// How much of it is noise now, 0 to 1.
    pub noise: f32,
    /// How far the way was open for a beep of an even row, 0 to 1.
    pub beeps: f32,
}

/// Sound to the signal.
///
/// What a game plays is the only thing every game has, so this is the source that always
/// exists. The low end goes to the grips as it is, left to left and right to right. Of the
/// rest only the first moment of every sudden sound goes to the triggers: a shot or a hit
/// passes, a voice or a held note does not.
///
/// The sound of a whole game is one mix, so music is in it too. [`FromSound::new`] takes it
/// as it is, [`FromSound::without_music`] leaves out what repeats, turns down what is held
/// and, once there is music, wants a hit: see [`Familiar`] and [`Strikes`].
#[derive(Debug, Clone)]
pub struct FromSound {
    sides: [Side; SIDES],
    music: Option<(Familiar, Strikes, Texture)>,
    /// Sound that is held back until it is known whether it is new.
    held: VecDeque<(f32, f32)>,
    /// How loud it was since the last [`FromSound::heard`].
    heard: Heard,
}

impl FromSound {
    /// `rate` is the number of samples of sound in a second.
    pub fn new(rate: u32) -> FromSound {
        FromSound {
            sides: [Side::new(rate); SIDES],
            music: None,
            held: VecDeque::new(),
            heard: Heard::default(),
        }
    }

    /// The same without the music in it. The signal comes [`Familiar::ahead`] samples late.
    pub fn without_music(rate: u32) -> FromSound {
        FromSound {
            music: Some((Familiar::new(rate), Strikes::new(rate), Texture::new(rate))),
            held: vec![(0.0, 0.0); Familiar::ahead(rate)].into(),
            ..FromSound::new(rate)
        }
    }

    /// How sure it is that music plays and is left out, 0 to 1.
    pub fn music(&self) -> f32 {
        self.music.as_ref().map_or(0.0, |(familiar, ..)| familiar.music())
    }

    /// How much the sound above the low end is noise, 0 to 1.
    pub fn noise(&self) -> f32 {
        self.music.as_ref().map_or(0.0, |(.., texture)| texture.noise())
    }

    /// How the sound of the last half second is spread over the pitches. Nothing while it
    /// is quiet, and nothing when music is not left out.
    pub fn shape(&self) -> Option<Shape> {
        self.music.as_ref().and_then(|(.., texture)| texture.shape())
    }

    /// What is known from elsewhere of the sound that plays now: see [`Texture::believe`].
    pub fn believe(&mut self, said: Option<bool>) {
        if let Some((.., texture)) = &mut self.music {
            texture.believe(said);
        }
    }

    /// One sample of stereo sound in, one instant of the signal out.
    pub fn push(&mut self, left: f32, right: f32) -> Frame {
        let (mut sound, mut new, mut goes_on, mut beeps) = ((left, right), [1.0; 2], 0.0, 0.0);
        if let Some((familiar, strikes, texture)) = &mut self.music {
            let middle = (left + right) / 2.0;
            new = familiar.push(middle);
            // What repeats is music, however much of it is noise.
            goes_on = texture.push(middle) * new[1] * TEXTURE;
            // An even row of beeps is a note that repeats, and is felt all the same.
            beeps = texture.beeps();
            goes_on = goes_on.max(beeps * BEEP);
            let struck = strikes.push(middle, familiar.music());
            new = [new[0] * struck[0], new[1] * struck[1]];
            self.held.push_back(sound);
            sound = self.held.pop_front().unwrap_or_default();
        }
        let (left_grip, left_trigger, left_upper) = self.sides[0].run(sound.0);
        let (right_grip, right_trigger, right_upper) = self.sides[1].run(sound.1);
        let (left_on, right_on) = (left_upper * goes_on, right_upper * goes_on);
        let frame = [
            left_grip * new[0] + left_on,
            right_grip * new[0] + right_on,
            left_trigger * new[1],
            right_trigger * new[1],
        ];
        let highest = |so_far: f32, left: f32, right: f32| so_far.max(left.abs()).max(right.abs());
        self.heard = Heard {
            low: highest(self.heard.low, left_grip, right_grip),
            low_kept: highest(self.heard.low_kept, left_grip * new[0], right_grip * new[0]),
            high: highest(self.heard.high, left_upper, right_upper),
            high_kept: highest(self.heard.high_kept, frame[2], frame[3]),
            texture: highest(self.heard.texture, left_on, right_on),
            noise: 0.0,
            beeps: self.heard.beeps.max(beeps),
        };
        frame
    }

    /// How loud the sound was since the last call, and how much of it became signal.
    pub fn heard(&mut self) -> Heard {
        Heard { noise: self.noise(), ..std::mem::take(&mut self.heard) }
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

/// How long after a press a sound still counts as what the press did, in seconds, and how
/// long its end then takes to fade.
const ANSWER_SECONDS: f32 = 0.3;
const ANSWER_FADE_SECONDS: f32 = 0.15;
/// What is left of a sound that no press came before.
const OTHERS: f32 = 0.4;
/// A player who touches nothing for so long, in seconds, is watching: a menu, a story, a pause.
/// The signal then fades in this time.
const WATCHING_SECONDS: f32 = 4.0;
const WATCHING_FADE_SECONDS: f32 = 1.0;

/// What a player did with the controller since the last time it was asked.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Touch {
    /// A button or a trigger went down.
    pub pressed: bool,
    /// Something is held or moved: a button, a trigger, a stick or the directional pad.
    pub busy: bool,
}

/// Weighs the signal by what the player does.
///
/// What a player does is what a game answers most, with its sound and with its own
/// vibration where it has one. So a sound right after a press is most likely the player's
/// own and felt in full, while others are felt softer. With two players each controller is
/// told its own. And while nobody plays, nothing vibrates.
#[derive(Debug, Clone)]
pub struct Answer {
    /// How much later than the press the vibration comes anyway, in seconds.
    delay: f32,
    /// What is left of a sound that no press came before.
    others: f32,
    /// How long ago every press was that still matters, in seconds.
    ages: VecDeque<f32>,
    /// For how long nothing was touched, in seconds.
    idle: f32,
}

impl Answer {
    /// `delay` is how long the signal is held back, in seconds. With `only` nothing is left of
    /// a sound that no press came before.
    pub fn new(delay: f32, only: bool) -> Answer {
        let others = if only { 0.0 } else { OTHERS };
        Answer { delay, others, ages: VecDeque::new(), idle: 0.0 }
    }

    /// `touch` is what was done since the previous call, `seconds` how long ago that call
    /// was. Returns the share of the signal that is kept, 0 to 1.
    pub fn step(&mut self, touch: Touch, seconds: f32) -> f32 {
        let seconds = if seconds.is_finite() { seconds.max(0.0) } else { 0.0 };
        self.ages.iter_mut().for_each(|age| *age += seconds);
        if touch.pressed {
            self.ages.push_back(0.0);
        }
        self.idle = if touch.pressed || touch.busy { 0.0 } else { self.idle + seconds };
        let over = self.delay + ANSWER_SECONDS + ANSWER_FADE_SECONDS;
        while self.ages.front().is_some_and(|age| *age >= over) {
            self.ages.pop_front();
        }
        let own = self
            .ages
            .iter()
            .filter(|age| **age >= self.delay)
            .map(|age| ((over - age) / ANSWER_FADE_SECONDS).clamp(0.0, 1.0))
            .fold(0.0, f32::max);
        let watching = self.idle - self.delay - WATCHING_SECONDS;
        let plays = (1.0 - watching / WATCHING_FADE_SECONDS).clamp(0.0, 1.0);
        plays * (self.others + (1.0 - self.others) * own)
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

    /// The strength of every place in every tick of a sound that went through [`Level`].
    fn levelled_strengths(sound: &[f32]) -> Vec<[f32; 4]> {
        let (mut level, mut from, mut strengths) =
            (Level::new(RATE), FromSound::new(RATE), Strengths::new(RATE));
        sound
            .chunks(TICK)
            .map(|tick| {
                for &sample in tick {
                    let (left, right) = level.push(sample, sample);
                    strengths.push(from.push(left, right));
                }
                strengths.take()
            })
            .collect()
    }

    #[test]
    fn how_loud_a_game_is_set_does_not_change_what_is_felt() {
        // Hits and a rumble, soft ones and loud ones, as a game at full volume plays them.
        let game = joined(&[
            hit(60.0, 0.9),
            silence(0.3),
            hit(1_500.0, 0.6),
            tone(50.0, 0.3, 1.0),
            hit(60.0, 0.1),
            silence(0.3),
            hit(2_000.0, 0.05),
            silence(0.3),
        ]);
        let full = levelled_strengths(&game);
        assert!(full.iter().any(|tick| tick[0] > 0.9) && full.iter().any(|tick| tick[2] > 0.5), "it is felt");
        // The same game turned down by 20 and by 34 dB, and turned up by 6.
        for volume in [0.1, 0.02, 2.0] {
            let turned: Vec<f32> = game.iter().map(|sample| sample * volume).collect();
            for (at, (felt, expected)) in levelled_strengths(&turned).iter().zip(&full).enumerate() {
                for place in 0..4 {
                    assert!(
                        (felt[place] - expected[place]).abs() < 0.02,
                        "volume {volume}, tick {at}, place {place}: {} and not {}",
                        felt[place],
                        expected[place]
                    );
                }
            }
        }
        // Without the step the game that was turned down is hardly felt: that is what it is for.
        let mut plain = (FromSound::new(RATE), Strengths::new(RATE));
        let mut most: f32 = 0.0;
        for tick in game.chunks(TICK) {
            for &sample in tick {
                plain.1.push(plain.0.push(sample * 0.1, sample * 0.1));
            }
            most = most.max(plain.1.take()[0]);
        }
        assert!(most < 0.8, "{most}");
    }

    #[test]
    fn a_quiet_time_stays_quiet_and_silence_is_not_turned_up_without_end() {
        let mut level = Level::new(RATE);
        // The loudest that comes out of a sound, once what was before it has come out.
        let play = |level: &mut Level, sound: Vec<f32>| {
            let out: Vec<f32> = sound.into_iter().map(|sample| level.push(sample, sample).0.abs()).collect();
            out[Level::ahead(RATE)..].iter().copied().fold(0.0, f32::max)
        };
        // Before anything was heard a faint sound is turned up by the most there is, 40 dB.
        assert!((level.gain() - 100.0).abs() < 0.01, "{}", level.gain());
        let faint = play(&mut level, tone(100.0, 0.001, 0.1));
        assert!((0.09..0.11).contains(&faint), "{faint}");
        // A loud moment comes out at full scale, also one beyond it.
        let loud = play(&mut level, tone(100.0, 0.5, 0.1));
        assert!((0.99..1.01).contains(&loud), "{loud}");
        let beyond = play(&mut level, tone(100.0, 2.0, 0.1));
        assert!((0.99..1.01).contains(&beyond), "{beyond}");
        // Ten seconds of a quiet scene after it are still as quiet as they were played.
        let quiet = play(&mut level, tone(100.0, 0.02, 10.0));
        assert!((0.0099..0.0107).contains(&quiet), "{quiet}");
        // Over minutes it is followed: 3 dB in one.
        play(&mut level, tone(100.0, 0.02, 50.0));
        assert!((0.68..0.74).contains(&level.gain()), "{}", level.gain());
        // What is not a number changes nothing.
        let before = level.gain();
        level.push(f32::NAN, f32::INFINITY);
        assert!((level.gain() - before).abs() < 0.001);
        // A sound that is over does not come out with the next one.
        play(&mut level, tone(100.0, 0.5, 0.1));
        level.rest();
        let after = play(&mut level, silence(0.1));
        assert_eq!(after, 0.0);
        let out: Vec<f32> = silence(0.02).into_iter().map(|sample| level.push(sample, sample).0).collect();
        assert!(out.iter().all(|sample| *sample == 0.0));
    }

    #[test]
    fn a_sound_that_rises_comes_out_whole() {
        // The first wave of a low hit, at any volume: it must not be pressed flat on its
        // way up, which would be felt as a click in the triggers.
        for volume in [1.0, 0.05] {
            let mut level = Level::new(RATE);
            let sound = joined(&[tone(60.0, 0.8 * volume, 0.1), silence(0.02)]);
            let out: Vec<f32> = sound.iter().map(|&sample| level.push(sample, sample).0).collect();
            let late = Level::ahead(RATE);
            for (at, &sample) in sound.iter().enumerate().take(samples(0.1)) {
                let expected = sample / (0.8 * volume);
                assert!((out[at + late] - expected).abs() < 0.001, "volume {volume}, sample {at}");
            }
        }
    }

    #[test]
    fn a_sound_that_goes_on_reaches_the_grips_softly_and_a_note_does_not() {
        let mut state = 7u32;
        let mut before = 0.0;
        // Noise with its low end taken off, as the hiss of a fire or of rain has next to none.
        let mut hiss = || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let x = (state >> 8) as f32 / (1 << 23) as f32 - 1.0;
            let bright = x - before;
            before = x;
            bright * 0.2
        };
        let note = |n: usize| {
            (1..12).map(|k| (TAU * 440.0 * k as f32 * n as f32 / RATE as f32).sin() / k as f32).sum::<f32>()
                * 0.2
        };
        let grips = |sound: &mut FromSound, wave: &mut dyn FnMut(usize) -> f32| {
            let frames: Vec<Frame> = (0..2 * RATE as usize).map(wave).map(|x| sound.push(x, x)).collect();
            let last = &frames[frames.len() - RATE as usize / 10..];
            (last.iter().map(|f| f[0] * f[0]).sum::<f32>() / last.len() as f32).sqrt()
        };
        let mut sound = FromSound::without_music(RATE);
        // Hiss has no low end and no sudden start, and is felt all the same: less than it
        // is loud, more once an effect is known to be in it, not at all once none is.
        let unknown = grips(&mut sound, &mut |_| hiss());
        assert!((0.02..0.06).contains(&unknown), "{unknown}");
        assert!(sound.heard().texture > 0.05 && sound.noise() > 0.7);
        sound.believe(Some(true));
        let named = grips(&mut sound, &mut |_| hiss());
        assert!(named > 1.8 * unknown, "{named} after {unknown}");
        sound.believe(Some(false));
        assert!(grips(&mut sound, &mut |_| hiss()) < 0.001);
        // A note that is held gives the grips nothing, whatever is known.
        sound.believe(Some(true));
        assert!(grips(&mut sound, &mut |n| note(n)) < 0.001);
        // With music wanted, nothing is told apart and nothing is added.
        let mut all = FromSound::new(RATE);
        assert!(grips(&mut all, &mut |_| hiss()) < 0.001);
        assert!(all.shape().is_none() && all.heard().texture == 0.0);
    }

    #[test]
    fn beeps_reach_the_grips_though_they_are_a_note_that_repeats() {
        // An alarm: a high note for 80 ms of every 160, or 150 of every 300.
        for (on, every) in [(0.08, 0.16), (0.15, 0.3)] {
            // It comes and goes within 5 ms, as a sound does that does not click.
            let beep = |n: usize| {
                let t = n as f32 / RATE as f32;
                let edge = ((t % every).min(on - t % every) / 0.005).clamp(0.0, 1.0);
                (TAU * 2_000.0 * t).sin() * 0.3 * edge
            };
            let mut sound = FromSound::without_music(RATE);
            let mut frames = Vec::new();
            for n in 0..20 * RATE as usize {
                frames.push(sound.push(beep(n), beep(n))[0].abs());
            }
            // By then it is music to the rule that goes by what repeats.
            assert!(sound.music() > 0.9, "{every}: {}", sound.music());
            assert!(sound.heard().beeps > 0.99);
            // The last seconds, from the start of a beep: the grips move with every beep and
            // rest between two.
            let step = (every * RATE as f32) as usize;
            let late = &frames[(18 * RATE as usize).next_multiple_of(step)..];
            let (mut with, mut without) = (0.0f32, 0.0f32);
            for start in (0..late.len() - step).step_by(step) {
                let highest = |part: &[f32]| part.iter().fold(0.0f32, |a, b| a.max(*b));
                // The way opens and closes some hundredths of a second after the sound.
                let lag = RATE as usize / 40;
                with = with.max(highest(&late[start + lag..start + (on * RATE as f32) as usize]));
                without =
                    without.max(highest(&late[start + (on * RATE as f32) as usize + 2 * lag..start + step]));
            }
            assert!(with > 0.15 && without < 0.01, "{every}: {with} with a beep, {without} between");
        }
        // One note that is held is no beep, and neither is a tune.
        let mut sound = FromSound::without_music(RATE);
        for n in 0..5 * RATE as usize {
            let t = n as f32 / RATE as f32;
            let hz = if t < 2.5 { 2_000.0 } else { 500.0 * (1.0 + (t / 0.16).floor() % 5.0) };
            sound.push((TAU * hz * t).sin() * 0.3, (TAU * hz * t).sin() * 0.3);
        }
        assert_eq!(sound.heard().beeps, 0.0);
    }

    #[test]
    fn noise_that_repeats_is_music_and_is_left_out() {
        let mut state = 3u32;
        let mut hiss = move || {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((state >> 8) as f32 / (1 << 23) as f32 - 1.0) * 0.3
        };
        // Half a second of hiss with a beat in it, played over and over, as a drum machine.
        let bar: Vec<f32> =
            (0..RATE as usize / 2).map(|n| hiss() * if n % 6_000 < 2_000 { 1.0 } else { 0.25 }).collect();
        let mut sound = FromSound::without_music(RATE);
        let mut passed = Vec::new();
        for second in 0..90 {
            for n in 0..RATE as usize {
                sound.push(bar[n % bar.len()], bar[n % bar.len()]);
            }
            passed.push((second, sound.heard().texture));
        }
        // At first it is noise like any other. Once it is known as music, it is not.
        assert!(passed[1].1 > 0.02, "{passed:?}");
        assert!(sound.music() > 0.9 && passed[89].1 < passed[1].1 / 10.0, "{passed:?}");
    }

    #[test]
    fn what_was_heard_tells_the_low_end_from_the_rest_and_what_became_of_each() {
        let mut sound = FromSound::new(RATE);
        let play = |sound: &mut FromSound, samples: Vec<f32>| {
            for sample in samples {
                sound.push(sample, sample);
            }
            sound.heard()
        };
        // A low tone: all of it goes on to the grips, and there is nothing above it.
        let low = play(&mut sound, tone(60.0, 0.5, 0.5));
        assert!(low.low > 0.3, "{low:?}");
        assert_eq!(low.low_kept, low.low);
        assert!(low.high < 0.05 && low.high_kept < 0.05, "{low:?}");
        // Asked again at once there was nothing in between.
        assert_eq!(sound.heard(), Heard::default());
        // A high sound that goes on, a hiss or a pot that boils: its start goes on to the
        // triggers, and once it has gone on for a while it is heard and nothing of it does.
        let start = play(&mut sound, tone(2_000.0, 0.5, 1.0));
        assert!(start.high > 0.3 && start.high_kept > 0.1, "{start:?}");
        let held = play(&mut sound, tone(2_000.0, 0.5, 0.5));
        assert!(held.high > 0.3, "{held:?}");
        assert_eq!(held.high_kept, 0.0);
        assert!(held.low < 0.05, "{held:?}");
        // Music that is left out is heard as loud as before and kept less.
        let mut without = FromSound::without_music(RATE);
        let beat = joined(&[hit(60.0, 0.5), silence(0.25)]);
        for _ in 0..80 {
            play(&mut without, beat.clone());
        }
        let known = play(&mut without, beat.clone());
        assert!(without.music() > 0.5, "music {}", without.music());
        assert!(known.low > 0.2 && known.low_kept < known.low / 2.0, "{known:?}");
    }

    #[test]
    fn what_is_far_below_the_loudest_is_not_played() {
        // 26 dB under full strength, and 10 dB under it.
        let faint = mixed(&at(Place::LeftGrip, &tone(55.0, 0.025, 0.3)), [0.8, 0.0, 0.0, 0.0], 80);
        assert_eq!(peak(&faint), 0.0);
        let clear = mixed(&at(Place::LeftGrip, &tone(55.0, 0.158, 0.3)), [0.8, 0.0, 0.0, 0.0], 80);
        assert!((peak(&clear) - 0.8 * 0.316).abs() < 0.01, "{}", peak(&clear));
    }

    const PRESS: Touch = Touch { pressed: true, busy: true };
    const HOLD: Touch = Touch { pressed: false, busy: true };
    const NOTHING: Touch = Touch { pressed: false, busy: false };

    #[test]
    fn only_what_follows_a_press_is_kept() {
        let mut answer = Answer::new(0.0, true);
        assert_eq!(answer.step(HOLD, 0.05), 0.0);
        assert_eq!(answer.step(PRESS, 0.05), 1.0);
        let after: Vec<f32> = (0..10).map(|_| answer.step(HOLD, 0.05)).collect();
        assert_eq!(after[..5], [1.0; 5]);
        assert!(after[6] > 0.0 && after[6] < 1.0, "{after:?}");
        assert_eq!(after[9], 0.0);
    }

    #[test]
    fn what_no_press_caused_is_softer() {
        let mut answer = Answer::new(0.0, false);
        assert_eq!(answer.step(HOLD, 0.05), OTHERS);
        assert_eq!(answer.step(PRESS, 0.05), 1.0);
    }

    #[test]
    fn a_press_waits_for_a_signal_that_is_held_back() {
        let mut answer = Answer::new(0.2, true);
        assert_eq!(answer.step(PRESS, 0.05), 0.0);
        let after: Vec<f32> = (0..16).map(|_| answer.step(HOLD, 0.05)).collect();
        assert_eq!(after[..3], [0.0; 3]);
        assert_eq!(after[4..8], [1.0; 4]);
        assert_eq!(after[15], 0.0);
    }

    #[test]
    fn nothing_vibrates_while_nobody_plays() {
        let mut answer = Answer::new(0.0, false);
        let idle: Vec<f32> = (0..120).map(|_| answer.step(NOTHING, 0.05)).collect();
        assert_eq!(idle[70], OTHERS, "3.5 s");
        assert_eq!(idle[110], 0.0, "5.5 s");
        // A stick that is held is playing, and so it comes back at once.
        assert_eq!(answer.step(HOLD, 0.05), OTHERS);
    }
}
