//! Sound that goes on and can be felt: a fire, rain, an engine, a pot that boils.
//!
//! Such a sound has no low end to speak of and no sudden start, so neither the grips nor the
//! triggers get anything of it from the other steps. What it has is its grain: it is noise,
//! with no pitch that stands out, where music and a voice are made of pitches. [`Texture`]
//! measures that, and says how much of the sound above the low end may go on to the grips.
//!
//! The grain alone cannot tell rain from a cymbal that rings or from applause. Something that
//! knows more can: a model that names kinds of sound, slowly, or what it said the last time
//! the same sound was heard, at once. [`Texture::believe`] takes either, and [`Remembered`]
//! keeps the second.

use std::ops::Range;

use crate::beeps::Beeps;
use crate::strikes::{PITCHES, SIZE, Spectrum};

/// Looks at the pitches in a second.
const LOOKS: u32 = 100;
/// The looks over which the strength of a pitch is taken together before the grain is
/// measured. One look alone makes noise look as uneven as it sounds even.
const TOGETHER: f32 = 4.0;
/// The ranges the grain is measured in, each by itself so that a sound that is darker or
/// brighter than another has the same grain, from the first edge to the last, in Hz.
const EDGES_HZ: [f32; 6] = [300.0, 600.0, 1_200.0, 2_400.0, 4_800.0, 9_600.0];
/// How even the pitches of a range are from where the sound counts as some noise to where
/// it counts as all noise: the share of their mean that their geometric mean has.
const NOISE: Range<f32> = 0.55..0.75;
/// Seconds in which the measure follows the sound. Shorter, and the hiss in a word passes.
const SETTLE_SECONDS: f32 = 0.4;
/// Below this level there is nothing to measure.
const QUIET: f32 = 0.002;
/// The same for a sound in which something that knows more has found an effect. Water that
/// is poured and wind are less even than rain, and pass here.
const NOISE_NAMED: Range<f32> = 0.25..0.45;
/// How far the way is open for noise of which nothing more is known.
const UNSURE: f32 = 0.5;
/// Seconds in which the way opens and closes, so that the grips are not switched.
const TURN_SECONDS: f32 = 0.25;
/// The same for a beep, which is short: fast enough to leave the time between two beeps
/// empty, and slow enough not to click.
const BEEP_TURN_SECONDS: f32 = 0.005;

/// Ranges of a [`Shape`], from `SHAPE_FROM_HZ` up, each `SHAPE_RATIO` times the one before.
pub const SHAPE_RANGES: usize = 12;
const SHAPE_FROM_HZ: f32 = 100.0;
const SHAPE_RATIO: f32 = 1.468;
/// Seconds over which a shape is taken. Longer, and a sound is known again more surely but
/// later.
const SHAPE_SECONDS: f32 = 0.5;

/// How a sound is spread over the pitches, taken over half a second: for each of twelve ranges
/// how far it is above or below the mean of all, in decibels.
///
/// It is what a sound is known again by. Nothing can be heard from it: it holds no order in
/// time, and twelve numbers for half a second are far from enough for a word.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape(pub [i8; SHAPE_RANGES]);

impl Shape {
    /// How far two shapes are apart, in decibels over all ranges.
    pub fn apart(&self, other: &Shape) -> f32 {
        let squares: f32 =
            self.0.iter().zip(&other.0).map(|(a, b)| f32::from(*a) - f32::from(*b)).map(|d| d * d).sum();
        (squares / SHAPE_RANGES as f32).sqrt()
    }

    /// Whether two shapes are near enough to be the same sound.
    pub fn same(&self, other: &Shape) -> bool {
        self.apart(other) <= SAME_DB
    }
}

#[derive(Debug, Clone)]
pub struct Texture {
    spectrum: Spectrum,
    sound: Vec<f32>,
    at: usize,
    /// Samples between two looks, and since the last one.
    every: usize,
    since: usize,
    strengths: Vec<f32>,
    /// The power of every pitch, taken over the last looks.
    power: Vec<f32>,
    /// For every range of the grain and of the shape the pitches it takes.
    grain: Vec<Range<usize>>,
    shape: Vec<Range<usize>>,
    /// The power in every range of the shape, taken over a second.
    spread: [f32; SHAPE_RANGES],
    noise: f32,
    level: f32,
    said: Option<bool>,
    open: f32,
    /// How far `open` moves in one sample.
    turn: f32,
    beeps: Beeps,
    /// The same two for a beep of an even row.
    beep: f32,
    beep_turn: f32,
}

impl Texture {
    pub fn new(rate: u32) -> Texture {
        let pitch = |hz: f32| ((hz * SIZE as f32 / rate as f32).round() as usize).min(PITCHES);
        let shape_edge = |n: usize| pitch(SHAPE_FROM_HZ * SHAPE_RATIO.powi(n as i32));
        Texture {
            spectrum: Spectrum::new(),
            sound: vec![0.0; SIZE],
            at: 0,
            every: (rate / LOOKS).max(1) as usize,
            since: 0,
            strengths: vec![0.0; PITCHES],
            power: vec![0.0; PITCHES],
            grain: EDGES_HZ.windows(2).map(|edges| pitch(edges[0])..pitch(edges[1])).collect(),
            shape: (0..SHAPE_RANGES)
                .map(|n| shape_edge(n)..shape_edge(n + 1).max(shape_edge(n) + 1).min(PITCHES))
                .collect(),
            spread: [0.0; SHAPE_RANGES],
            noise: 0.0,
            level: 0.0,
            said: None,
            open: 0.0,
            turn: 1.0 / (TURN_SECONDS * rate as f32),
            beeps: Beeps::default(),
            beep: 0.0,
            beep_turn: 1.0 / (BEEP_TURN_SECONDS * rate as f32),
        }
    }

    /// One sample in. How much of the sound above the low end may go on to the grips, 0 to 1.
    pub fn push(&mut self, sample: f32) -> f32 {
        self.sound[self.at] = if sample.is_finite() { sample } else { 0.0 };
        self.at = (self.at + 1) % SIZE;
        self.since += 1;
        if self.since >= self.every {
            self.since = 0;
            self.look();
        }
        let to = self.wanted();
        self.open += (to - self.open).clamp(-self.turn, self.turn);
        let to = if self.beeps.sounding() { 1.0 } else { 0.0 };
        self.beep += (to - self.beep).clamp(-self.beep_turn, self.beep_turn);
        self.open
    }

    /// How far the way is open for a beep: all the way while a beep of an even row sounds,
    /// as of an alarm, and not at all between two of them. What is known of the sound from
    /// elsewhere plays no part, and neither does whether the row is taken for music.
    pub fn beeps(&self) -> f32 {
        self.beep
    }

    fn look(&mut self) {
        self.spectrum.of(&self.sound, self.at, &mut self.strengths);
        let above = &self.strengths[self.grain[0].start..self.grain[self.grain.len() - 1].end];
        let loud = above.iter().map(|s| s * s).sum::<f32>().sqrt() > QUIET;
        self.beeps.look(above, loud);
        for (power, strength) in self.power.iter_mut().zip(&self.strengths) {
            *power += (strength * strength - *power) / TOGETHER;
        }
        let (mut even, mut all) = (0.0, 0.0);
        for range in &self.grain {
            let pitches = &self.power[range.clone()];
            let mean = pitches.iter().sum::<f32>() / pitches.len() as f32;
            if mean > 0.0 {
                let logs =
                    pitches.iter().map(|p| p.max(mean * 1e-6).ln()).sum::<f32>() / pitches.len() as f32;
                even += logs.exp() * pitches.len() as f32;
                all += mean * pitches.len() as f32;
            }
        }
        let by = 1.0 / (SETTLE_SECONDS * LOOKS as f32);
        self.level += (all.sqrt() - self.level) * by;
        let noise = if all.sqrt() > QUIET { even / all } else { 0.0 };
        self.noise += (noise - self.noise) * by;
        for (spread, range) in self.spread.iter_mut().zip(&self.shape) {
            let power = self.power[range.clone()].iter().sum::<f32>();
            *spread += (power - *spread) / (SHAPE_SECONDS * LOOKS as f32);
        }
    }

    fn wanted(&self) -> f32 {
        let (bar, most) = match self.said {
            Some(true) => (NOISE_NAMED, 1.0),
            Some(false) => return 0.0,
            None => (NOISE, UNSURE),
        };
        ((self.noise - bar.start) / (bar.end - bar.start)).clamp(0.0, 1.0) * most
    }

    /// What is known of the sound that plays now from elsewhere: there is an effect in it,
    /// there is none, or nothing is known.
    pub fn believe(&mut self, said: Option<bool>) {
        self.said = said;
    }

    /// How much the sound above the low end is noise, 0 to 1.
    pub fn noise(&self) -> f32 {
        self.noise
    }

    /// The shape of the last second. Nothing while it is quiet.
    pub fn shape(&self) -> Option<Shape> {
        if self.level <= QUIET {
            return None;
        }
        let db: Vec<f32> = self.spread.iter().map(|power| 10.0 * power.max(1e-12).log10()).collect();
        let mean = db.iter().sum::<f32>() / SHAPE_RANGES as f32;
        let mut shape = [0; SHAPE_RANGES];
        shape.iter_mut().zip(&db).for_each(|(to, db)| *to = (db - mean).round().clamp(-90.0, 90.0) as i8);
        Some(Shape(shape))
    }
}

/// Two shapes this near, in decibels, are the same sound.
const SAME_DB: f32 = 3.0;
/// The shapes that are kept. A game has some dozens of sounds that go on.
const MOST: usize = 256;
/// Times a sound has to be named before what was said of it is believed at once.
const TIMES: u32 = 2;
/// The share of those times that have to agree.
const AGREE: f32 = 0.75;
/// The times after which a new naming still counts for this much.
const LONGEST: u32 = 8;

/// Sounds that were named before, so that they are known at once the next time.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Remembered {
    known: Vec<(Shape, f32, u32)>,
}

impl Remembered {
    fn nearest(&self, shape: &Shape) -> Option<usize> {
        let apart = |n: &usize| self.known[*n].0.apart(shape);
        (0..self.known.len())
            .min_by(|a, b| apart(a).total_cmp(&apart(b)))
            .filter(|n| self.known[*n].0.same(shape))
    }

    /// What was said of this sound before: one to feel or not. Nothing for a sound that is
    /// new, was named too few times, or was named both ways.
    pub fn recall(&self, shape: &Shape) -> Option<bool> {
        let (_, felt, times) = self.known[self.nearest(shape)?];
        match () {
            () if times < TIMES => None,
            () if felt >= AGREE => Some(true),
            () if felt <= 1.0 - AGREE => Some(false),
            () => None,
        }
    }

    /// The sound of this shape was named: one to feel, or not.
    pub fn learn(&mut self, shape: Shape, felt: bool) {
        let felt = f32::from(u8::from(felt));
        match self.nearest(&shape) {
            Some(n) => {
                let known = &mut self.known[n];
                known.2 = known.2.saturating_add(1);
                known.1 += (felt - known.1) / known.2.min(LONGEST) as f32;
            }
            None => {
                if self.known.len() >= MOST {
                    // The one named the fewest times makes room.
                    let least = (0..self.known.len()).min_by_key(|n| self.known[*n].2).unwrap_or(0);
                    self.known.swap_remove(least);
                }
                self.known.push((shape, felt, 1));
            }
        }
    }

    pub fn len(&self) -> usize {
        self.known.len()
    }

    pub fn is_empty(&self) -> bool {
        self.known.is_empty()
    }

    /// As text, a line for every sound: the share of times it was one to feel in percent,
    /// the times, and its shape.
    pub fn to_text(&self) -> String {
        let line = |(shape, felt, times): &(Shape, f32, u32)| {
            let shape: Vec<String> = shape.0.iter().map(i8::to_string).collect();
            format!("{:.0} {times} {}\n", felt * 100.0, shape.join(" "))
        };
        self.known.iter().map(line).collect()
    }

    /// From that text. A line that is not one is left out, and so is all beyond the most
    /// that are kept.
    pub fn from_text(text: &str) -> Remembered {
        let line = |line: &str| -> Option<(Shape, f32, u32)> {
            let mut words = line.split_ascii_whitespace();
            let felt: f32 = words.next()?.parse().ok().filter(|felt| (0.0..=100.0).contains(felt))?;
            let times: u32 = words.next()?.parse().ok().filter(|times| *times > 0)?;
            let shape: Vec<i8> = words.map(|word| word.parse().ok()).collect::<Option<_>>()?;
            Some((Shape(shape.try_into().ok()?), felt / 100.0, times))
        };
        Remembered { known: text.lines().filter_map(line).take(MOST).collect() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RATE: u32 = 48_000;

    /// Noise that is the same every time, and the same with its high end taken off or with
    /// its low end taken off.
    fn noise(seconds: f32, seed: u32, tilt: i8) -> Vec<f32> {
        let mut state = seed.wrapping_mul(2_654_435_761).wrapping_add(1);
        let (mut slow, mut before) = (0.0f32, 0.0f32);
        (0..(seconds * RATE as f32) as usize)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                let x = (state >> 8) as f32 / (1 << 23) as f32 - 1.0;
                slow += (x - slow) * 0.1;
                let bright = x - before;
                before = x;
                0.3 * match tilt {
                    -1 => slow * 3.0,
                    1 => bright * 0.7,
                    _ => x,
                }
            })
            .collect()
    }

    /// A note with its overtones, as an instrument or a voice makes one.
    fn note(seconds: f32, hz: f32) -> Vec<f32> {
        (0..(seconds * RATE as f32) as usize)
            .map(|n| {
                (1..12)
                    .map(|k| {
                        (std::f32::consts::TAU * hz * k as f32 * n as f32 / RATE as f32).sin() / k as f32
                    })
                    .sum::<f32>()
                    * 0.2
            })
            .collect()
    }

    fn after(texture: &mut Texture, sound: &[f32]) -> f32 {
        sound.iter().map(|sample| texture.push(*sample)).last().unwrap()
    }

    #[test]
    fn noise_opens_the_way_and_a_note_or_silence_does_not() {
        let mut texture = Texture::new(RATE);
        // Noise of which nothing more is known passes in part.
        assert!((after(&mut texture, &noise(2.0, 1, 0)) - UNSURE).abs() < 0.01);
        assert!(texture.noise() > NOISE.end, "{}", texture.noise());
        // A note closes it again, and so does silence.
        assert_eq!(after(&mut texture, &note(2.0, 440.0)), 0.0);
        assert!(texture.noise() < NOISE_NAMED.start, "{}", texture.noise());
        assert!(after(&mut texture, &noise(2.0, 2, 0)) > 0.4);
        assert_eq!(after(&mut texture, &vec![0.0; 2 * RATE as usize]), 0.0);
        assert!(texture.shape().is_none());
        // It opens and closes over a quarter of a second, not at once.
        let mut texture = Texture::new(RATE);
        let way: Vec<f32> = noise(2.0, 3, 0).iter().map(|sample| texture.push(*sample)).collect();
        assert!(way.windows(2).all(|w| (w[1] - w[0]).abs() <= 1.01 / (TURN_SECONDS * RATE as f32)));
    }

    #[test]
    fn what_is_known_of_the_sound_counts_for_more_than_its_grain() {
        let mut texture = Texture::new(RATE);
        after(&mut texture, &noise(2.0, 1, 0));
        // It is known to be no effect: closed, however much it is noise.
        texture.believe(Some(false));
        assert_eq!(after(&mut texture, &noise(1.0, 2, 0)), 0.0);
        // It is known to be one: open all the way.
        texture.believe(Some(true));
        assert!((after(&mut texture, &noise(1.0, 3, 0)) - 1.0).abs() < 0.01);
        // A note stays closed even then: what is named is only let in more easily.
        assert_eq!(after(&mut texture, &note(2.0, 330.0)), 0.0);
        // Noise and a note together are too uneven alone, and pass once an effect is named.
        let both: Vec<f32> = noise(3.0, 4, 0).iter().zip(note(3.0, 330.0)).map(|(n, t)| n + t).collect();
        texture.believe(None);
        let unknown = after(&mut texture, &both);
        assert!((NOISE_NAMED.start..NOISE.start).contains(&texture.noise()), "{}", texture.noise());
        texture.believe(Some(true));
        assert!(unknown == 0.0 && after(&mut texture, &both) > 0.2);
    }

    #[test]
    fn a_sound_is_known_again_by_its_shape_however_loud_it_is() {
        let shape = |sound: &[f32], by: f32| {
            let mut texture = Texture::new(RATE);
            sound.iter().for_each(|sample| {
                texture.push(sample * by);
            });
            texture.shape().unwrap()
        };
        let (dark, bright) = (shape(&noise(2.0, 1, -1), 1.0), shape(&noise(2.0, 1, 1), 1.0));
        // The same kind of noise at another time and a tenth as loud is the same sound.
        assert!(
            dark.apart(&shape(&noise(2.0, 9, -1), 0.1)) < SAME_DB,
            "{}",
            dark.apart(&shape(&noise(2.0, 9, -1), 0.1))
        );
        assert!(bright.apart(&shape(&noise(2.0, 7, 1), 0.1)) < SAME_DB);
        // Dark noise and bright noise are not.
        assert!(dark.apart(&bright) > 3.0 * SAME_DB, "{}", dark.apart(&bright));
    }

    #[test]
    fn a_sound_is_believed_once_it_was_named_twice_the_same_way() {
        let shape = |n: i8| Shape([n, -n, 2 * n, 0, 5, -5, n, n, 0, 0, 1, -1]);
        let mut remembered = Remembered::default();
        assert_eq!(remembered.recall(&shape(10)), None);
        remembered.learn(shape(10), true);
        assert_eq!(remembered.recall(&shape(10)), None);
        remembered.learn(shape(11), true);
        // A shape a little off is the same sound, one far off is not.
        assert_eq!((remembered.recall(&shape(10)), remembered.len()), (Some(true), 1));
        assert_eq!(remembered.recall(&shape(30)), None);
        remembered.learn(shape(30), false);
        remembered.learn(shape(30), false);
        assert_eq!(remembered.recall(&shape(30)), Some(false));
        // Named the other way half the time, it is not known any more. Named so for good, it
        // is known as the other.
        remembered.learn(shape(30), true);
        assert_eq!(remembered.recall(&shape(30)), None);
        (0..6).for_each(|_| remembered.learn(shape(30), true));
        assert_eq!(remembered.recall(&shape(30)), Some(true));
    }

    #[test]
    fn what_is_remembered_comes_back_from_its_text_and_stays_small() {
        let shape = |n: usize| {
            Shape(std::array::from_fn(|i| if i == n % SHAPE_RANGES { 40 } else { -(n as i8 % 30) - 20 }))
        };
        let mut remembered = Remembered::default();
        remembered.learn(shape(1), true);
        remembered.learn(shape(1), true);
        remembered.learn(shape(2), false);
        let text = remembered.to_text();
        assert_eq!(text.lines().count(), 2);
        assert_eq!(Remembered::from_text(&text), remembered);
        // Lines that are not a sound are left out, whatever they are.
        let junk = format!(
            "{text}\n100 2 1 2 3\nfelt 2 0 0 0 0 0 0 0 0 0 0 0 0\n101 1 0 0 0 0 0 0 0 0 0 0 0 0\n50 0 0 0 0 0 0 0 0 0 0 0 0 0\n"
        );
        assert_eq!(Remembered::from_text(&junk), remembered);
        // It never grows beyond its size, and the sound named most often stays.
        let mut remembered = Remembered::default();
        (0..5).for_each(|_| remembered.learn(Shape([90; SHAPE_RANGES]), true));
        for n in 0..3 * MOST {
            remembered.learn(
                Shape(std::array::from_fn(|i| ((n >> (i % 10)) as i8 % 2) * 40 - 20 + (n / 1024) as i8 * 9)),
                false,
            );
        }
        assert_eq!(remembered.len(), MOST);
        assert_eq!(remembered.recall(&Shape([90; SHAPE_RANGES])), Some(true));
        assert_eq!(Remembered::from_text(&remembered.to_text().repeat(2)).len(), MOST);
    }
}
