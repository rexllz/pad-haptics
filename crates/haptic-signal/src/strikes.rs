//! Tells a strike from a note, by how a sound is spread over pitch and time.
//!
//! A note is narrow in pitch and stays. A strike is wide in pitch and short. Two things
//! follow from that, and both are old and well known:
//!
//! - **Apart.** Every pitch is compared with its own recent past and with its neighbors. What
//!   stands out from the past is the strike, what stands out from the neighbors is the note
//!   (harmonic-percussive separation by medians, FitzGerald 2010). Held notes are turned down,
//!   and so every shot of a burst is felt by itself instead of one long push.
//! - **Hits.** A hit is a rise in several ranges of pitch at once that is unusual for the last
//!   second, where a note that slides does not count as a rise (after SuperFlux, Böck and
//!   Widmer 2013). While music plays, only what begins with a hit is let through.
//!
//! Nothing here decides alone that a sound is not felt while there is no music, so an engine
//! and a long rumble stay.

use std::f32::consts::PI;
use std::ops::RangeInclusive;

/// Samples looked at together, and samples from one look to the next: 21 ms and 5 ms at the
/// pace games play at.
pub(crate) const SIZE: usize = 1024;
const HOP: usize = 240;
pub(crate) const PITCHES: usize = SIZE / 2;

/// Looks that make the recent past of a pitch, 85 ms.
const PAST: usize = 17;
/// For the grips and for the triggers: the range of pitch, in Hz, and how many neighbors on
/// each side a pitch is compared with.
const APART: [(f32, f32, usize); 2] = [(40.0, 150.0, 4), (280.0, 8_000.0, 8)];
/// What is left of a note that nothing else sounds with.
const NOTE: f32 = 0.3;
/// A sound that is a strike by this share is not turned down at all.
const STRIKE: f32 = 0.5;

/// The ranges a hit is looked for in, in Hz: the thump, the body and the crack of it.
const RANGES: [(f32, f32); 3] = [(30.0, 150.0), (150.0, 1_500.0), (2_000.0, 8_000.0)];
/// How many of them have to rise together. One of them has to be the thump or the crack.
const TOGETHER: usize = 2;
/// Looks that say what is usual, a bit more than a second, and how many are needed to tell.
const USUAL: usize = 240;
const USUAL_FROM: usize = 20;
/// A hit is this many median deviations above the median of all ranges together, and a range
/// takes part from this many. The rest keeps silence from making everything unusual.
const UNUSUAL: f32 = 8.0;
const TAKES_PART: f32 = 2.0;
const LEAST_DEVIATION: f32 = 0.002;
const LEAST_ABOVE: f32 = 0.01;
const LEAST_PART: f32 = 0.004;

/// After a hit the sound is let through for so long, in seconds, and fades in so long.
const OPEN_SECONDS: f32 = 0.12;
const FADE_SECONDS: f32 = 0.2;
/// It stays open for an explosion that goes on: for so long at most, in seconds, while the
/// low end is above this share of its loudest, which is forgotten in about a second.
const LONGEST_SECONDS: f32 = 1.0;
const GOES_ON: f32 = 0.35;

/// The middle one of `values`, which are put in another order.
fn median(values: &mut [f32]) -> f32 {
    let middle = values.len() / 2;
    *values.select_nth_unstable_by(middle, f32::total_cmp).1
}

/// The last values of something, to tell what is usual.
#[derive(Debug, Clone)]
struct Lately {
    values: Vec<f32>,
    at: usize,
    sorted: Vec<f32>,
}

impl Lately {
    fn new() -> Lately {
        Lately { values: Vec::with_capacity(USUAL), at: 0, sorted: Vec::with_capacity(USUAL) }
    }

    fn add(&mut self, value: f32) {
        if self.values.len() < USUAL {
            self.values.push(value);
        } else {
            self.values[self.at] = value;
            self.at = (self.at + 1) % USUAL;
        }
    }

    /// The level that is `deviations` above the usual one. `None` while too little is known.
    fn above(&mut self, deviations: f32) -> Option<f32> {
        if self.values.len() < USUAL_FROM {
            return None;
        }
        self.sorted.clear();
        self.sorted.extend_from_slice(&self.values);
        let usual = median(&mut self.sorted);
        for value in &mut self.sorted {
            *value = (*value - usual).abs();
        }
        Some(usual + deviations * median(&mut self.sorted).max(LEAST_DEVIATION))
    }
}

/// How strong every pitch is in a stretch of sound.
#[derive(Debug, Clone)]
pub(crate) struct Spectrum {
    window: Vec<f32>,
    turns: Vec<(f32, f32)>,
    work: Vec<(f32, f32)>,
}

impl Spectrum {
    pub(crate) fn new() -> Spectrum {
        let part = |i: usize| 2.0 * PI * i as f32 / SIZE as f32;
        Spectrum {
            window: (0..SIZE).map(|i| 0.5 - 0.5 * part(i).cos()).collect(),
            turns: (0..SIZE / 2).map(|i| (part(i).cos(), -part(i).sin())).collect(),
            work: vec![(0.0, 0.0); SIZE],
        }
    }

    /// `sound` is a ring whose oldest sample is at `first`.
    pub(crate) fn of(&mut self, sound: &[f32], first: usize, strengths: &mut [f32]) {
        for (i, place) in self.work.iter_mut().enumerate() {
            let from = i.reverse_bits() >> (usize::BITS - SIZE.trailing_zeros());
            *place = (sound[(first + from) % SIZE] * self.window[from], 0.0);
        }
        let mut half = 1;
        while half < SIZE {
            for block in self.work.chunks_exact_mut(2 * half) {
                let (low, high) = block.split_at_mut(half);
                let turns = self.turns.iter().step_by(SIZE / (2 * half));
                for ((a, b), turn) in low.iter_mut().zip(high).zip(turns) {
                    let turned = (b.0 * turn.0 - b.1 * turn.1, b.0 * turn.1 + b.1 * turn.0);
                    *b = (a.0 - turned.0, a.1 - turned.1);
                    *a = (a.0 + turned.0, a.1 + turned.1);
                }
            }
            half *= 2;
        }
        for (strength, (re, im)) in strengths.iter_mut().zip(&self.work) {
            *strength = re.hypot(*im) / (SIZE / 4) as f32;
        }
    }
}

/// How much of what is heard is struck and not held, for the grips and for the triggers.
#[derive(Debug, Clone)]
pub struct Strikes {
    /// Seconds from one look to the next.
    seconds: f32,
    spectrum: Spectrum,
    sound: Vec<f32>,
    at: usize,
    got: usize,
    strengths: Vec<f32>,
    /// The strengths of the last looks.
    past: Vec<Vec<f32>>,
    looks: usize,
    /// The last look on a scale where loudness matters little.
    before: Vec<f32>,
    apart: [(RangeInclusive<usize>, usize); 2],
    near: Vec<f32>,
    ranges: [RangeInclusive<usize>; 3],
    usual: Lately,
    usual_in: [Lately; 3],
    /// Seconds since the sound was last let through, and since the last hit began.
    shut_for: f32,
    began: f32,
    /// The loudest low end lately.
    loudest: f32,
    kept: [f32; 2],
}

impl Strikes {
    /// `rate` is the number of samples of sound in a second.
    pub fn new(rate: u32) -> Strikes {
        let width = rate as f32 / SIZE as f32;
        let pitch = |hz: f32| ((hz / width).round() as usize).clamp(1, PITCHES - 2);
        Strikes {
            seconds: HOP as f32 / rate as f32,
            spectrum: Spectrum::new(),
            sound: vec![0.0; SIZE],
            at: 0,
            got: 0,
            strengths: vec![0.0; PITCHES],
            past: vec![vec![0.0; PITCHES]; PAST],
            looks: 0,
            before: vec![0.0; PITCHES],
            apart: APART.map(|(from, to, near)| (pitch(from)..=pitch(to), near)),
            near: Vec::new(),
            ranges: RANGES.map(|(from, to)| pitch(from)..=pitch(to)),
            usual: Lately::new(),
            usual_in: [Lately::new(), Lately::new(), Lately::new()],
            shut_for: f32::MAX,
            began: f32::MAX,
            loudest: 0.0,
            kept: [1.0; 2],
        }
    }

    /// One sample of sound in, and how sure it is that there is music, 0 to 1. Returns how
    /// much of the low end, for the grips, and of the rest, for the triggers, is kept.
    pub fn push(&mut self, sample: f32, music: f32) -> [f32; 2] {
        // One sample that is not a number would spoil everything it is looked at with.
        self.sound[self.at] = if sample.is_finite() { sample.clamp(-4.0, 4.0) } else { 0.0 };
        self.at = (self.at + 1) % SIZE;
        self.got += 1;
        if self.got == HOP {
            self.got = 0;
            self.look(music);
        }
        self.kept
    }

    fn look(&mut self, music: f32) {
        self.spectrum.of(&self.sound, self.at, &mut self.strengths);
        self.past[self.looks % PAST].copy_from_slice(&self.strengths);
        self.looks += 1;
        let open = 1.0 - music * (1.0 - self.open());
        self.kept = [0, 1].map(|part| open * self.struck(part));
    }

    /// The share of one part of the sound that is kept because it is struck.
    fn struck(&mut self, part: usize) -> f32 {
        let (range, near) = self.apart[part].clone();
        let (mut struck, mut whole) = (0.0, f32::MIN_POSITIVE);
        for pitch in range {
            let mut past: [f32; PAST] = std::array::from_fn(|i| self.past[i][pitch]);
            let note = median(&mut past).powi(2);
            self.near.clear();
            let around = pitch.saturating_sub(near).max(1)..(pitch + near + 1).min(PITCHES);
            self.near.extend_from_slice(&self.strengths[around]);
            let strike = median(&mut self.near).powi(2);
            let power = self.strengths[pitch].powi(2);
            whole += power;
            struck += power * strike / (strike + note).max(f32::MIN_POSITIVE);
        }
        NOTE + (1.0 - NOTE) * (struck / whole / STRIKE).min(1.0)
    }

    /// Look for a hit. Returns how far the way is open for what it sounds like, 0 to 1.
    fn open(&mut self) -> f32 {
        let mut rises = [0.0; 3];
        for (rise, range) in rises.iter_mut().zip(&self.ranges) {
            let pitches = range.end() - range.start() + 1;
            for pitch in range.clone() {
                // Next to a pitch that was there already it is the same note, sliding.
                let before = self.before[pitch - 1].max(self.before[pitch]).max(self.before[pitch + 1]);
                *rise += ((10.0 * self.strengths[pitch]).ln_1p() - before).max(0.0) / pitches as f32;
            }
        }
        for (before, strength) in self.before.iter_mut().zip(&self.strengths) {
            *before = (10.0 * strength).ln_1p();
        }
        let whole = rises.iter().sum::<f32>();
        let unusual = self.usual.above(UNUSUAL).is_some_and(|usual| whole > usual + LEAST_ABOVE);
        self.usual.add(whole);
        let takes_part: [bool; 3] = std::array::from_fn(|i| {
            let part = self.usual_in[i].above(TAKES_PART).is_some_and(|usual| rises[i] > usual + LEAST_PART);
            self.usual_in[i].add(rises[i]);
            part
        });
        let together = takes_part.iter().filter(|part| **part).count() >= TOGETHER;

        let low = self.strengths[self.ranges[0].clone()].iter().map(|s| s * s).sum::<f32>().sqrt();
        self.shut_for += self.seconds;
        self.began += self.seconds;
        self.loudest *= (-self.seconds).exp();
        if unusual && together && (takes_part[0] || takes_part[2]) {
            (self.shut_for, self.began) = (0.0, 0.0);
            self.loudest = self.loudest.max(low);
        } else if self.began < LONGEST_SECONDS && low > GOES_ON * self.loudest {
            self.shut_for = 0.0;
            self.loudest = self.loudest.max(low);
        }
        ((OPEN_SECONDS + FADE_SECONDS - self.shut_for) / FADE_SECONDS).clamp(0.0, 1.0)
    }
}

#[cfg(test)]
mod tests {
    use std::f32::consts::TAU;

    use super::*;

    const RATE: u32 = 48_000;

    /// What is kept of the grips at the end of every look, while `music` is heard.
    fn kept(music: f32, seconds: f32, sound: impl Fn(f32) -> f32) -> Vec<f32> {
        let mut strikes = Strikes::new(RATE);
        let count = (seconds * RATE as f32) as usize;
        let all: Vec<f32> =
            (0..count).map(|i| strikes.push(sound(i as f32 / RATE as f32), music)[0]).collect();
        all.chunks(HOP).map(|look| look[look.len() - 1]).collect()
    }

    /// A thump at two seconds that dies away in `seconds`, with a crack at its start.
    fn thump(t: f32, seconds: f32) -> f32 {
        let since = t - 2.0;
        if since < 0.0 {
            return 0.0;
        }
        let crack = (TAU * 3_100.0 * since).sin() * (TAU * 4_700.0 * since).sin() * (-since / 0.01).exp();
        0.5 * (-since / seconds).exp() * (TAU * 60.0 * since).sin() + 0.5 * crack
    }

    fn note(t: f32) -> f32 {
        0.3 * (TAU * 70.0 * t).sin()
    }

    /// The look at `seconds`.
    fn look(seconds: f32) -> usize {
        (seconds * RATE as f32) as usize / HOP
    }

    #[test]
    fn a_spectrum_shows_a_tone_at_its_pitch() {
        let sound: Vec<f32> = (0..SIZE).map(|i| (TAU * 40.0 * i as f32 / SIZE as f32).sin()).collect();
        let mut strengths = vec![0.0; PITCHES];
        Spectrum::new().of(&sound, 0, &mut strengths);
        assert!((strengths[40] - 1.0).abs() < 1e-3, "{}", strengths[40]);
        assert!(strengths[45] < 1e-3 && strengths[10] < 1e-3);
    }

    #[test]
    fn a_held_note_is_turned_down_but_not_off() {
        let kept = kept(0.0, 3.0, note);
        let late = kept[look(2.5)];
        assert!((NOTE..NOTE + 0.2).contains(&late), "{late}");
    }

    #[test]
    fn a_hit_opens_the_way_through_music() {
        let kept = kept(1.0, 4.0, |t| note(t) + thump(t, 0.05));
        assert!(kept[look(1.9)] < 0.05, "before: {}", kept[look(1.9)]);
        let best = kept[look(2.0)..look(2.05)].iter().copied().fold(0.0, f32::max);
        assert!(best > 0.5, "at the hit: {best}");
        assert!(kept[look(3.5)] < 0.05, "after: {}", kept[look(3.5)]);
    }

    #[test]
    fn a_long_explosion_stays_open_longer_than_a_short_hit() {
        let open = |seconds| kept(1.0, 4.0, |t| thump(t, seconds)).iter().filter(|kept| **kept > 0.1).count();
        assert!(open(0.8) > open(0.03) + look(0.2), "{} and {}", open(0.8), open(0.03));
    }

    #[test]
    fn a_sample_that_is_no_number_does_not_stay() {
        let mut strikes = Strikes::new(RATE);
        for sample in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            strikes.push(sample, 0.0);
        }
        for i in 0..RATE {
            assert!(strikes.push((i as f32 * 0.01).sin(), 0.5).iter().all(|kept| (0.0..=1.0).contains(kept)));
        }
    }
}
