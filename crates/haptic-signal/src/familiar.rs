//! Tells music from what happens in a game, by what repeats.
//!
//! Music repeats: a beat, a bar, a phrase, and in a game the whole piece. Hits and steps do
//! not, or not for long and not in time. So the level of a few bands is remembered for some
//! seconds. Every distance back in time is scored by how well the sound rose then where it
//! rises now. Once a distance stands out for a while there is music, and what was heard that
//! long ago is what to expect now. Only what goes beyond it is new.
//!
//! Until then everything is new, so sound without music is left as it is.
//!
//! Taking a repeating background from similar moments in the past is the idea of REPET-SIM
//! (Rafii and Pardo, 2012, and for sound as it arrives, 2013). This is a much smaller
//! relative of it: it works on levels, and it never rebuilds the sound.

use std::f64::consts::PI;
use std::ops::Range;

/// The bands: how many, the middle of the lowest, how many times as high the next one is,
/// and how narrow they are.
const BANDS: usize = 16;
const LOWEST_HZ: f64 = 42.0;
const BAND_RATIO: f64 = 1.44;
const BAND_Q: f64 = 2.0;

/// Steps in a second. Distances back in time are counted in steps.
const PACE: usize = 200;
/// The distances that are scored: from a fast beat to a phrase of several bars.
const NEAREST: usize = PACE * 35 / 100;
const FARTHEST: usize = PACE * 20;
/// An earlier moment may be off by this many steps either way.
const SLACK: usize = 2;
const MEMORY: usize = FARTHEST + 2 * SLACK + 1;
/// Steps the signal is held back, so that what is new is known before it is felt.
const AHEAD: usize = 2;

/// Levels are not told apart below this, 60 dB under full scale.
const FLOOR: f32 = 0.001;
/// How fast a level falls, as the share of the way that one step goes.
const FALL: f32 = 0.3;
/// A rise is measured from the highest level in this many steps. They are 40 ms, longer than one
/// swing of anything heard, so a low note or an engine does not seem to rise with every swing.
const BEFORE: usize = 8;
/// A rise below this, about 1 dB, is the ripple of a held note.
const LEAST: f32 = 0.1;
/// The steepest rise that counts, as a natural logarithm. One loud hit must not outweigh a
/// whole bar.
const STEEPEST: f32 = 1.0;
/// The mean of every rise is taken over this many seconds.
const MEAN_SECONDS: f32 = 2.0;
/// The scores forget in this many seconds. Long, because hits cover the beat and only time
/// brings it out.
const SCORE_SECONDS: f32 = 20.0;
/// The distances are looked through every this many steps, once this many are known.
const LOOK_EVERY: usize = 4;
const LOOK_FROM: usize = NEAREST + 2 * PACE;

/// How far a score has to stand out from all the others, in standard deviations, to count at
/// all and to count in full. The best of many scores without any music is at 3 to 5.
const STANDS_OUT: Range<f32> = 4.0..6.0;
/// The same for the height of the score, where 1 is a perfect repetition.
const HIGH: Range<f32> = 0.08..0.18;
/// A score this high needs not stand out. When every beat is like the last, no distance does.
const VERY_HIGH: Range<f32> = 0.3..0.5;
/// How many steps have to match. A few hits always match some others by chance.
const MATCHES: Range<f32> = 12.0..24.0;
/// How much has to rise at all, as the sum of squares a perfect match would give. What is
/// left of an engine or a held note is under 15, and music with a beat is at 50 and more.
const MOVES: Range<f32> = 15.0..25.0;
/// How long it has to last before it counts in full, in seconds, and the share of that time
/// that goes by before it counts at all. A burst of fire matches itself for a moment.
const SURE_SECONDS: f32 = 5.0;
const SURE_FROM: f32 = 0.5;

/// Most distances that are asked what to expect, how many steps they are apart at least, and
/// how well each has to score compared to the best.
const WITNESSES: usize = 5;
const APART: usize = PACE / 8;
const NEARLY_BEST: f32 = 0.35;
/// Music is never as loud twice: up to this many times what is expected is still expected.
const MARGIN: f32 = 1.4;
/// The share of a sound that has to be new to be felt at all and to be felt whole.
const NEW: Range<f32> = 0.35..0.75;

/// Where `value` is between the ends of `range`, 0 to 1.
fn along(value: f32, range: &Range<f32>) -> f32 {
    ((value - range.start) / (range.end - range.start)).clamp(0.0, 1.0)
}

/// A number for every band.
type Levels = [f32; BANDS];

/// A band-pass filter and the level behind it.
#[derive(Debug, Clone, Copy)]
struct Band {
    b: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
    sum: f32,
    level: f32,
}

impl Band {
    fn new(rate: f64, hz: f64) -> Band {
        let (sin, cos) = (2.0 * PI * hz.min(rate * 0.45) / rate).sin_cos();
        let alpha = sin / (2.0 * BAND_Q);
        let a0 = 1.0 + alpha;
        Band {
            b: (alpha / a0) as f32,
            a1: (-2.0 * cos / a0) as f32,
            a2: ((1.0 - alpha) / a0) as f32,
            z1: 0.0,
            z2: 0.0,
            sum: 0.0,
            level: 0.0,
        }
    }

    fn run(&mut self, x: f32) {
        let y = self.b * x + self.z1;
        self.z1 = self.z2 - self.a1 * y;
        self.z2 = -self.b * x - self.a2 * y;
        self.sum += y * y;
    }

    /// The level of the step that ends now. It rises at once and falls slowly.
    fn step(&mut self, samples: usize) -> f32 {
        let now = (std::mem::take(&mut self.sum) / samples as f32).sqrt();
        self.level = if now > self.level { now } else { self.level + FALL * (now - self.level) };
        self.level
    }
}

/// Bands that are judged together. What repeats in the low end need not repeat above it.
#[derive(Debug, Clone)]
struct Part {
    /// The bands the beat is looked for in.
    beat: Range<usize>,
    /// The bands that are felt.
    felt: Range<usize>,
    rises: Vec<Levels>,
    /// How well the past matches at every distance, before it is divided by what a perfect
    /// match would give; the sum of the squares of the same; and what a perfect match would
    /// give, for now and for every step remembered.
    sums: Vec<f32>,
    squares: Vec<f32>,
    own: f32,
    owns: Vec<f32>,
    scores: Vec<f32>,
    /// The distances that say what to expect.
    witnesses: Vec<usize>,
    /// How clearly one distance stands out, and the same after it lasted, 0 to 1.
    clear: f32,
    lasting: f32,
}

impl Part {
    fn new(beat: Range<usize>, felt: Range<usize>) -> Part {
        Part {
            beat,
            felt,
            rises: vec![[0.0; BANDS]; MEMORY],
            sums: vec![0.0; FARTHEST],
            squares: vec![0.0; FARTHEST],
            own: 0.0,
            owns: vec![0.0; MEMORY],
            scores: Vec::with_capacity(FARTHEST),
            witnesses: Vec::with_capacity(WITNESSES),
            clear: 0.0,
            lasting: 0.0,
        }
    }

    fn step(&mut self, at: usize, rises: &Levels) {
        let here = at % MEMORY;
        let keep = 1.0 - 1.0 / (SCORE_SECONDS * PACE as f32);
        let mut mine = [0.0; BANDS];
        mine[self.beat.clone()].copy_from_slice(&rises[self.beat.clone()]);
        self.rises[here] = mine;
        self.own = self.own * keep + mine.iter().map(|rise| rise * rise).sum::<f32>();
        self.owns[here] = self.own;
        let scored = self.sums.iter_mut().zip(&mut self.squares).enumerate().skip(NEAREST);
        for (back, (sum, squares)) in scored {
            let then = &self.rises[(here + MEMORY - back) % MEMORY];
            let match_now = mine.iter().zip(then).map(|(a, b)| a * b).sum::<f32>();
            *sum = *sum * keep + match_now;
            *squares = *squares * keep * keep + match_now * match_now;
        }
        if at.is_multiple_of(LOOK_EVERY) {
            self.look(at);
        }
        self.lasting = (self.lasting + 1.0 / (SURE_SECONDS * PACE as f32)).min(self.clear);
    }

    /// Find the distances that stand out.
    fn look(&mut self, at: usize) {
        self.witnesses.clear();
        self.clear = 0.0;
        let known = at.min(FARTHEST);
        if known < LOOK_FROM {
            return;
        }
        self.scores.clear();
        self.scores.extend((NEAREST..known).map(|back| {
            let perfect = (self.own * self.owns[(at + MEMORY - back) % MEMORY]).sqrt();
            if perfect > FLOOR { self.sums[back] / perfect } else { 0.0 }
        }));
        let count = self.scores.len() as f32;
        let mean = self.scores.iter().sum::<f32>() / count;
        let spread = (self.scores.iter().map(|s| (s - mean).powi(2)).sum::<f32>() / count).sqrt();
        let mut peaks: Vec<(f32, usize)> = self
            .scores
            .windows(3)
            .enumerate()
            .filter(|(_, near)| near[1] > mean && near[1] >= near[0] && near[1] > near[2])
            .map(|(i, near)| (near[1] - mean, NEAREST + i + 1))
            .collect();
        peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
        let Some(&(best, back)) = peaks.first() else { return };
        let matches = self.sums[back].powi(2) / self.squares[back].max(f32::MIN_POSITIVE);
        self.clear = along(best / spread.max(FLOOR), &STANDS_OUT)
            .min(along(best, &HIGH))
            .max(along(best, &VERY_HIGH))
            .min(along(matches, &MATCHES))
            .min(along(self.own, &MOVES));
        for (score, back) in peaks {
            if self.witnesses.len() == WITNESSES || score < NEARLY_BEST * best {
                break;
            }
            if self.witnesses.iter().all(|other| other.abs_diff(back) >= APART) {
                self.witnesses.push(back);
            }
        }
    }

    /// How sure it is that there is music, 0 to 1.
    fn sure(&self) -> f32 {
        along(self.lasting, &(SURE_FROM..1.0))
    }

    /// The share of what is felt that goes beyond what the witnesses say.
    fn new_share(&self, at: usize, levels: &[Levels]) -> f32 {
        let sure = self.sure();
        if sure == 0.0 || self.witnesses.is_empty() {
            return 1.0;
        }
        let (mut new, mut whole) = (0.0, FLOOR * FLOOR);
        for band in self.felt.clone() {
            let mut said = [0.0f32; WITNESSES];
            let said = &mut said[..self.witnesses.len()];
            for (said, back) in said.iter_mut().zip(&self.witnesses) {
                let first = at + MEMORY - back - SLACK;
                *said =
                    (first..=first + 2 * SLACK).map(|step| levels[step % MEMORY][band]).fold(0.0, f32::max);
            }
            // The middle one: a hit that one of them remembers is not expected again.
            said.sort_by(f32::total_cmp);
            let expected = said[said.len() / 2] * MARGIN * sure;
            let level = levels[at % MEMORY][band];
            new += (level * level - expected * expected).max(0.0);
            whole += level * level;
        }
        along(new / whole, &NEW)
    }
}

/// How much of what is heard is new, and how much is music that was heard before.
#[derive(Debug, Clone)]
pub struct Familiar {
    bands: [Band; BANDS],
    /// Samples in a step, and how many of this step have come.
    samples: usize,
    got: usize,
    /// How many steps there were. A step is kept at its number, modulo [`MEMORY`].
    at: usize,
    levels: Vec<Levels>,
    /// The logarithm of the last levels, and the last rises, newest first.
    last: [Levels; BEFORE],
    rises: [Levels; 3],
    mean: Levels,
    /// The grips and the triggers.
    parts: [Part; 2],
    new: [f32; 2],
}

impl Familiar {
    /// `rate` is the number of samples of sound in a second.
    pub fn new(rate: u32) -> Familiar {
        Familiar {
            bands: std::array::from_fn(|i| Band::new(f64::from(rate), LOWEST_HZ * BAND_RATIO.powi(i as i32))),
            samples: (rate as usize / PACE).max(1),
            got: 0,
            at: 0,
            levels: vec![[0.0; BANDS]; MEMORY],
            last: [[FLOOR.ln(); BANDS]; BEFORE],
            rises: [[0.0; BANDS]; 3],
            mean: [0.0; BANDS],
            // The grips take the sound below 90 Hz, but a bass drum shows itself up to 260.
            parts: [Part::new(0..6, 0..4), Part::new(6..BANDS, 6..BANDS)],
            new: [1.0; 2],
        }
    }

    /// How many samples the sound has to be held back to fit what [`Familiar::push`] says.
    pub fn ahead(rate: u32) -> usize {
        AHEAD * (rate as usize / PACE).max(1)
    }

    /// One sample of sound in. Returns how much of the low end, for the grips, and of the
    /// rest, for the triggers, is new: 0 to 1.
    pub fn push(&mut self, sample: f32) -> [f32; 2] {
        // One sample that is not a number would stay in the filters for ever.
        let sample = if sample.is_finite() { sample.clamp(-4.0, 4.0) } else { 0.0 };
        for band in &mut self.bands {
            band.run(sample);
        }
        self.got += 1;
        if self.got == self.samples {
            self.got = 0;
            self.step();
        }
        self.new
    }

    /// How sure it is that there is music, 0 to 1.
    pub fn music(&self) -> f32 {
        self.parts.iter().map(Part::sure).fold(0.0, f32::max)
    }

    fn step(&mut self) {
        let blend = 1.0 / (MEAN_SECONDS * PACE as f32);
        let levels: Levels = std::array::from_fn(|i| self.bands[i].step(self.samples));
        let logs = levels.map(|level| (level + FLOOR).ln());
        let mut rises = [0.0; BANDS];
        for i in 0..BANDS {
            let before = self.last.iter().map(|last| last[i]).fold(f32::MIN, f32::max);
            let rise = (logs[i] - before - LEAST).clamp(0.0, STEEPEST);
            self.mean[i] += blend * (rise - self.mean[i]);
            rises[i] = rise - self.mean[i];
        }
        self.last.rotate_right(1);
        self.last[0] = logs;
        self.rises = [rises, self.rises[0], self.rises[1]];
        // Spread over three steps, so that a beat that is a step early still matches.
        let spread: Levels =
            std::array::from_fn(|i| 0.5 * self.rises[0][i] + self.rises[1][i] + 0.5 * self.rises[2][i]);
        self.levels[self.at % MEMORY] = levels;
        for (part, new) in self.parts.iter_mut().zip(&mut self.new) {
            part.step(self.at, &spread);
            *new = part.new_share(self.at, &self.levels);
        }
        self.at += 1;
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;
    use crate::{FromSound, Strengths};

    const RATE: u32 = 48_000;
    /// Samples in a twentieth of a second, the pace at which motors are told their strength.
    const TICK: usize = 2_400;
    /// By now music has been recognized.
    const KNOWN: f32 = 15.0;
    const END: f32 = 30.0;

    /// Numbers that look random and are the same in every run.
    struct Dice(u32);

    impl Dice {
        /// From 0 to 1.
        fn roll(&mut self) -> f32 {
            self.0 = self.0.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            (self.0 >> 8) as f32 / (1 << 24) as f32
        }
    }

    fn silence() -> Vec<f32> {
        vec![0.0; (END * RATE as f32) as usize]
    }

    /// Add a low thump with some noise on top, which dies away in `seconds`.
    fn thump(sound: &mut [f32], at: f32, hz: f32, level: f32, seconds: f32) {
        let mut dice = Dice(1);
        let first = (at * RATE as f32) as usize;
        for (i, sample) in sound[first..].iter_mut().take((seconds * 6.0 * RATE as f32) as usize).enumerate()
        {
            let t = i as f32 / RATE as f32;
            *sample += level * (-t / seconds).exp() * ((TAU * hz * t).sin() + 0.3 * (dice.roll() - 0.5));
        }
    }

    /// Two beats a second with a bass line of four notes and a pattern of two bars.
    fn song(sound: &mut [f32]) {
        for beat in 0..(END * 2.0) as usize - 2 {
            let at = beat as f32 * 0.5;
            if beat % 8 != 5 {
                thump(sound, at, 55.0, 0.3, 0.07);
            }
            thump(sound, at + 0.25, [65.0, 82.0, 73.0, 98.0][beat / 2 % 4], 0.15, 0.1);
            thump(sound, at, 2_000.0, 0.1, 0.03);
        }
    }

    /// Hits at moments that follow no beat.
    fn hits(sound: &mut [f32], level: f32) -> Vec<f32> {
        let mut dice = Dice(7);
        let mut moments = Vec::new();
        let mut at = 1.0;
        while at < END - 1.0 {
            thump(sound, at, 60.0, level, 0.08);
            moments.push(at);
            at += 0.6 + 2.0 * dice.roll();
        }
        moments
    }

    /// The stronger grip in every twentieth of a second.
    fn grips(mut from: FromSound, sound: &[f32]) -> Vec<f32> {
        let mut strengths = Strengths::new(RATE);
        sound
            .chunks(TICK)
            .map(|tick| {
                tick.iter().for_each(|&s| strengths.push(from.push(s, s)));
                let [left, right, ..] = strengths.take();
                left.max(right)
            })
            .collect()
    }

    /// The share of the time after [`KNOWN`] in which the grips move.
    fn moving(ticks: &[f32]) -> f32 {
        let ticks = &ticks[(KNOWN * 20.0) as usize..];
        ticks.iter().filter(|strength| **strength > 0.06).count() as f32 / ticks.len() as f32
    }

    /// How many of `moments` after [`KNOWN`] are felt, and how many there are.
    fn felt(ticks: &[f32], moments: &[f32]) -> (usize, usize) {
        let late: Vec<usize> =
            moments.iter().filter(|at| **at > KNOWN).map(|at| (at * 20.0) as usize).collect();
        let felt = late.iter().filter(|at| ticks[**at..**at + 3].iter().any(|s| *s > 0.5)).count();
        (felt, late.len())
    }

    #[test]
    fn music_alone_is_left_out() {
        let mut sound = silence();
        song(&mut sound);
        assert!(moving(&grips(FromSound::new(RATE), &sound)) > 0.5);
        let ticks = grips(FromSound::without_music(RATE), &sound);
        assert!(moving(&ticks) < 0.02, "{}", moving(&ticks));
    }

    #[test]
    fn hits_are_felt_through_music() {
        let mut sound = silence();
        song(&mut sound);
        let moments = hits(&mut sound, 0.6);
        let ticks = grips(FromSound::without_music(RATE), &sound);
        let (felt, all) = felt(&ticks, &moments);
        assert!(felt * 10 >= all * 8, "{felt} of {all}");
        assert!(moving(&ticks) < 0.4, "{}", moving(&ticks));
    }

    #[test]
    fn without_music_every_hit_stays() {
        let mut sound = silence();
        let moments = hits(&mut sound, 0.6);
        let (felt, all) = felt(&grips(FromSound::without_music(RATE), &sound), &moments);
        assert_eq!(felt, all);
    }

    #[test]
    fn a_burst_of_fire_is_not_music() {
        let mut sound = silence();
        let mut shots = Vec::new();
        for shot in 0..25 {
            shots.push(KNOWN + 1.0 + shot as f32 * 0.1);
            thump(&mut sound, KNOWN + 1.0 + shot as f32 * 0.1, 70.0, 0.5, 0.03);
        }
        let (felt, all) = felt(&grips(FromSound::without_music(RATE), &sound), &shots);
        assert!(felt * 10 >= all * 9, "{felt} of {all}");
    }

    #[test]
    fn a_steady_engine_is_not_music() {
        let sound: Vec<f32> =
            (0..silence().len()).map(|i| 0.4 * (TAU * 60.0 * i as f32 / RATE as f32).sin()).collect();
        let ticks = grips(FromSound::without_music(RATE), &sound);
        assert!(moving(&ticks) > 0.99, "{}", moving(&ticks));
    }

    #[test]
    fn the_signal_is_late_by_what_it_says() {
        let mut sound = vec![0.0; RATE as usize];
        thump(&mut sound, 0.5, 60.0, 0.5, 0.1);
        let (mut plain, mut late) = (FromSound::new(RATE), FromSound::without_music(RATE));
        // Strikes weigh the signal, so only the moment of its crest is the same.
        let crest = |from: &mut FromSound| {
            let grips: Vec<f32> = sound.iter().map(|&s| from.push(s, s)[0].abs()).collect();
            (0..grips.len()).max_by(|a, b| grips[*a].total_cmp(&grips[*b])).unwrap()
        };
        let (plain, late) = (crest(&mut plain), crest(&mut late));
        assert!(late.abs_diff(plain + Familiar::ahead(RATE)) < RATE as usize / 1000, "{plain} and {late}");
    }

    #[test]
    fn a_sample_that_is_no_number_does_not_stay() {
        let mut familiar = Familiar::new(RATE);
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            familiar.push(sample);
        }
        for i in 0..RATE {
            let new = familiar.push((i as f32 * 0.01).sin());
            assert!(new.iter().all(|share| share.is_finite()));
        }
        assert!(familiar.levels.iter().flatten().all(|level| level.is_finite()));
    }

    #[test]
    fn an_engine_is_not_music_at_any_speed() {
        for hz in (30..120).step_by(9) {
            let mut familiar = Familiar::new(RATE);
            let mut music = 0.0f32;
            for i in 0..RATE * 12 {
                let turn = TAU * (hz as f32 * i as f32 / RATE as f32).fract();
                familiar.push(0.3 * turn.sin() + 0.12 * (2.0 * turn).sin() + 0.06 * (3.0 * turn).sin());
                music = music.max(familiar.music());
            }
            assert_eq!(music, 0.0, "{hz} Hz");
        }
    }
}
