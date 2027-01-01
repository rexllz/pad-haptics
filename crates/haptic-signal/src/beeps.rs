//! Beeps: one pitch that is switched on and off evenly, as an alarm, a timer or a warning is.
//!
//! A game tells the player something with such a sound, so it is worth feeling. To the other
//! steps it is music: it is a note, and it repeats. It is often softer than the music, too.
//! What sets it apart is how exact it is: the same pitch, as loud and as long every time,
//! gone in between, and back after the same time. A tune changes its pitch, a drum has none,
//! and a note that is struck or plucked dies away.
//!
//! Four such beeps make a row, and the fourth is the first that is felt: music plays three
//! notes alike often enough. Once there is a row, the next beep is expected at its time and
//! needs no more than to be there, so music that is louder for a moment does not hide it.

use std::collections::VecDeque;
use std::ops::{Range, RangeInclusive};

/// Looks that are remembered: five seconds, at the hundred looks a second of
/// [`Texture`](crate::Texture). That is four beeps that come a second and a half apart.
const REMEMBERED: usize = 500;
/// The beeps that were before the one that sounds now, for a row to begin.
const BEFORE: usize = 3;
/// The share of the sound above the low end that the pitch has to hold for a row to begin
/// with it. A warning is made to be heard over the music, not to drown it.
const STANDS_OUT: f32 = 0.25;
/// Looks a beep lasts. Shorter is a tick, longer is a note that is held.
const SOUNDS: RangeInclusive<usize> = 5..=50;
/// Looks between two beeps. Longer, and they are single sounds.
const SILENT: RangeInclusive<usize> = 6..=150;
/// The pitch sounds while it has this share of the power of the beep: 3 dB down.
const THERE: f32 = 0.5;
/// The looks in which the power of the beep that sounds now is looked for.
const LATELY: usize = 8;
/// Half of the looks between two beeps have at most this share of the power of the beeps,
/// 7 dB down: the pitch is gone, though music may touch it now and then. And it is gone that
/// far within [`EDGE`] looks before a beep and after it: it is switched, and does not swell
/// or die away as a bell, a string and a drum do.
const GONE: f32 = 0.2;
const EDGE: usize = 2;
/// The time from one beep to the next may differ from the one before by two looks and this
/// share. People do not play that evenly.
const EVEN: f32 = 0.06;
/// A beep may be longer than another by two looks and this share.
const ALIKE: f32 = 0.2;
/// And louder by this factor, 4 dB.
const AS_LOUD: f32 = 2.5;
/// More than this share of the looks between two beeps with another pitch that holds half
/// of the sound, and the beeps are notes of a tune.
const OTHERS: f32 = 0.6;
/// Once there is a row: the share of its time by which a beep may come early or late beside
/// two looks, and the beeps that may be missing before the row is over. A beep that comes
/// early or late moves the time of the row by a quarter of that, so a warning that gets
/// faster is followed and a note of the music at that pitch does not pull the row away.
const EARLY_OR_LATE: f32 = 0.06;
const MISSING: u8 = 2;

/// A row of beeps that goes on.
#[derive(Debug, Clone)]
struct Row {
    pitch: Range<usize>,
    /// The power of a beep, looks from one to the next, and looks one lasts.
    power: f32,
    every: usize,
    lasts: usize,
    /// Looks since the last beep began, or since it was due.
    since: usize,
    /// Whether that beep still sounds.
    sounds: bool,
    missing: u8,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct Beeps {
    /// The power of every pitch in each of the last looks.
    looks: VecDeque<Vec<f32>>,
    row: Option<Row>,
}

impl Beeps {
    /// One look at the sound above the low end: the strength of each of its pitches, and
    /// whether it is loud enough to be anything.
    pub(crate) fn look(&mut self, strengths: &[f32], loud: bool) {
        let mut powers = if self.looks.len() >= REMEMBERED {
            self.looks.pop_front().unwrap_or_default()
        } else {
            Vec::with_capacity(strengths.len())
        };
        powers.clear();
        powers.extend(strengths.iter().map(|s| s * s));
        self.looks.push_back(powers);
        self.row = match self.row.take() {
            Some(row) => self.on(row),
            None if loud => self.begins(),
            None => None,
        };
    }

    /// Whether a beep sounds now that is the fourth, or a later one, of an even row.
    pub(crate) fn sounding(&self) -> bool {
        self.row.as_ref().is_some_and(|row| row.sounds)
    }

    /// The power of a pitch, which is three neighbours as one tone spreads over them, this
    /// many looks back.
    fn power(&self, pitch: &Range<usize>, back: usize) -> f32 {
        self.looks[self.looks.len() - 1 - back][pitch.clone()].iter().sum()
    }

    /// The row one look later.
    fn on(&self, mut row: Row) -> Option<Row> {
        row.since += 1;
        let there = self.power(&row.pitch, 0) >= THERE * THERE * row.power;
        let slack = 2 + (row.every as f32 * EARLY_OR_LATE) as usize;
        if row.since <= row.lasts + 2 {
            // Within the beep, where one look may slip.
            row.sounds = there;
        } else if row.sounds && there {
            // It goes on, and is no beep when it does not end.
            if row.since > row.lasts + row.lasts / 2 + 3 {
                return None;
            }
        } else if there && row.since + slack >= row.every && row.since <= row.every + slack {
            row.every = ((3 * row.every + row.since + 2) / 4).max(*SOUNDS.start() + *SILENT.start());
            (row.since, row.sounds, row.missing) = (0, true, 0);
        } else {
            row.sounds = false;
            if row.since > row.every + slack {
                row.since -= row.every;
                row.missing += 1;
                if row.missing > MISSING {
                    return None;
                }
            }
        }
        Some(row)
    }

    /// A row that begins: the pitch that stands out now, if it sounded twice before in the
    /// same way.
    fn begins(&self) -> Option<Row> {
        let now = self.looks.back()?;
        let all: f32 = now.iter().sum();
        let top = (0..now.len()).max_by(|a, b| now[*a].total_cmp(&now[*b]))?;
        let pitch = top.saturating_sub(1)..(top + 2).min(now.len());
        // From here on the newest look is the first.
        let power = |back: usize| self.power(&pitch, back);
        let loudest = (0..LATELY.min(self.looks.len())).map(power).fold(0.0, f32::max);
        if all <= 0.0 || power(0) < STANDS_OUT * all || power(0) < THERE * loudest {
            return None;
        }
        let mut there: Vec<bool> = (0..self.looks.len()).map(|back| power(back) >= THERE * loudest).collect();
        // One look that differs from both beside it is a slip of the measure.
        for at in 1..there.len().saturating_sub(1) {
            if there[at] != there[at - 1] && there[at] != there[at + 1] {
                there[at] = there[at - 1];
            }
        }
        // Looks with the pitch and without it in turn: this beep, then for each beep before
        // it the time without and the beep.
        let mut ends = [0usize; 1 + 2 * BEFORE];
        let mut run = 0;
        for at in 1..there.len() {
            if there[at] != there[at - 1] {
                ends[run] = at;
                run += 1;
                if run == ends.len() {
                    break;
                }
            }
        }
        // The last of them must have its own start remembered, with what was before it.
        if run < ends.len() || ends[run - 1] + EDGE > there.len() {
            return None;
        }
        let this = 0..ends[0];
        let gaps: [Range<usize>; BEFORE] = std::array::from_fn(|n| ends[2 * n]..ends[2 * n + 1]);
        let beeps: [Range<usize>; BEFORE] = std::array::from_fn(|n| ends[2 * n + 1]..ends[2 * n + 2]);
        let means = beeps.clone().map(|beep| beep.clone().map(power).sum::<f32>() / beep.len() as f32);
        let (soft, strong) =
            (means.iter().copied().fold(f32::MAX, f32::min), means.iter().copied().fold(0.0, f32::max));
        let switched = |beep: &Range<usize>| {
            // From where it has half of its own loudest power, at either end.
            let most = beep.clone().map(power).fold(0.0, f32::max);
            let full = |back: &usize| power(*back) >= THERE * most;
            let (last, first) = (beep.clone().find(full), beep.clone().rev().find(full));
            last.zip(first).is_some_and(|(last, first)| {
                power(last - EDGE) <= GONE * most && power(first + EDGE) <= GONE * most
            })
        };
        let gone = |gap: &Range<usize>| {
            let mut powers: Vec<f32> = gap.clone().map(power).collect();
            powers.sort_by(f32::total_cmp);
            powers[powers.len() / 2] <= GONE * soft
        };
        // A tune plays other notes where a row of beeps has nothing.
        let others = gaps.iter().flat_map(Clone::clone).filter(|&back| {
            let look = &self.looks[self.looks.len() - 1 - back];
            let top = (0..look.len()).max_by(|a, b| look[*a].total_cmp(&look[*b])).unwrap_or(0);
            let near: f32 = look[top.saturating_sub(1)..(top + 2).min(look.len())].iter().sum();
            !pitch.contains(&top) && near >= 0.5 * look.iter().sum::<f32>() && near >= GONE * soft
        });
        let between: usize = gaps.iter().map(Range::len).sum();
        let times: [usize; BEFORE] = std::array::from_fn(|n| gaps[n].len() + beeps[n].len());
        let (near, far) = (*times.iter().min()?, *times.iter().max()?);
        let (short, long) = (beeps.iter().map(Range::len).min()?, beeps.iter().map(Range::len).max()?);
        let row = this.len() >= 2
            && this.len() <= long + 2
            && beeps.iter().all(|beep| SOUNDS.contains(&beep.len()) && switched(beep))
            && gaps.iter().all(|gap| SILENT.contains(&gap.len()) && gone(gap))
            && (far - near) as f32 <= 2.0 + EVEN * far as f32
            && (long - short) as f32 <= 2.0 + ALIKE * short as f32
            && strong <= AS_LOUD * soft
            && others.count() as f32 <= OTHERS * between as f32;
        row.then(|| Row {
            pitch,
            power: (soft + strong) / 2.0,
            every: times[0],
            lasts: long,
            since: this.len() - 1,
            sounds: true,
            missing: 0,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PITCHES: usize = 200;

    /// One look with this pitch at this strength over a little of everything.
    fn look(beeps: &mut Beeps, pitch: usize, strength: f32) -> bool {
        let mut strengths = vec![0.01; PITCHES];
        strengths[pitch] = strength.max(0.01);
        beeps.look(&strengths, true);
        beeps.sounding()
    }

    /// A row of looks after a moment of nothing: for each part how many looks the pitch
    /// sounds and how many it is gone.
    fn row(beeps: &mut Beeps, pitch: usize, parts: &[(usize, usize)]) -> Vec<bool> {
        let mut sounding: Vec<bool> = (0..5).map(|_| look(beeps, pitch, 0.0)).collect();
        for &(on, off) in parts {
            sounding.extend((0..on + off).map(|at| look(beeps, pitch, if at < on { 1.0 } else { 0.0 })));
        }
        sounding[5..].to_vec()
    }

    fn none(sounding: &[bool]) -> bool {
        sounding.iter().all(|on| !on)
    }

    #[test]
    fn an_even_row_of_beeps_is_known_from_the_fourth() {
        for (on, off) in [(8, 8), (15, 15), (10, 20), (11, 89), (30, 70)] {
            let sounding = row(&mut Beeps::default(), 40, &[(on, off); 7]);
            let beep = |n: usize| &sounding[n * (on + off)..n * (on + off) + on];
            let gap = |n: usize| &sounding[n * (on + off) + on..(n + 1) * (on + off)];
            assert!((0..3).all(|n| none(beep(n))), "{on}/{off}: too early");
            // The one that makes the row is known with its second look, the later ones at once.
            assert!(beep(3)[1..].iter().all(|on| *on) && none(gap(3)), "{on}/{off}: the fourth");
            for n in 4..7 {
                assert!(beep(n).iter().all(|on| *on), "{on}/{off}: beep {n}");
                assert!(none(gap(n)), "{on}/{off}: after beep {n}");
            }
        }
    }

    #[test]
    fn a_note_a_tune_a_tick_and_a_bell_are_not_beeps() {
        // A note that is held, one that is played now and then, and two sounds and no more.
        assert!(none(&row(&mut Beeps::default(), 40, &[(250, 10), (250, 10)])));
        assert!(none(&row(&mut Beeps::default(), 40, &[(10, 40), (10, 90), (10, 25), (10, 60), (10, 33)])));
        assert!(none(&row(&mut Beeps::default(), 40, &[(10, 10), (10, 200)])));
        // A tune of four notes: each pitch comes back evenly, but the others play between.
        let mut beeps = Beeps::default();
        assert!((0..320).all(|at| !look(&mut beeps, 40 + 5 * (at / 10 % 4), 1.0)));
        // The tick of a clock: even, and too short. And beeps with next to no time between
        // them, or with so much that each is a sound of its own.
        assert!(none(&row(&mut Beeps::default(), 40, &[(3, 47); 8])));
        assert!(none(&row(&mut Beeps::default(), 40, &[(10, 4); 8])));
        assert!(none(&row(&mut Beeps::default(), 40, &[(10, 170); 6])));
        // A note that swells and dies away, evenly: it is not switched.
        let mut beeps = Beeps::default();
        for at in 0..8 * 40 {
            let swell = [0.0, 0.3, 0.5, 0.7, 1.0, 1.0, 1.0, 1.0, 1.0, 1.0, 0.7, 0.5, 0.3];
            assert!(!look(&mut beeps, 40, swell.get(at % 40).copied().unwrap_or(0.0)));
        }
        // A bell that is struck evenly: it dies away, where a beep stays as it began.
        let mut beeps = Beeps::default();
        for at in 0..8 * 24 {
            assert!(!look(&mut beeps, 40, if at % 24 < 12 { 0.75f32.powi(at % 24) } else { 0.0 }));
        }
        // A pitch that only gets softer between two beeps, by 5 dB, was not switched off.
        let mut beeps = Beeps::default();
        for at in 0..8 * 40 {
            let between = if (12..38).contains(&(at % 40)) { 0.56 } else { 0.0 };
            assert!(!look(&mut beeps, 40, if at % 40 < 10 { 1.0 } else { between }));
        }
        // Long and short in turn, or loud and soft in turn, are not one row: no beep of the
        // second kind is ever felt.
        for (lasts, strength) in [(16, 1.0), (8, 0.55)] {
            let mut beeps = Beeps::default();
            for at in 0..12 * 40 {
                let second = at / 40 % 2 == 1;
                let on = at % 40 < if second { lasts } else { 8 };
                let sounding = look(
                    &mut beeps,
                    40,
                    if !on {
                        0.0
                    } else if second {
                        strength
                    } else {
                        1.0
                    },
                );
                assert!(!(sounding && second), "{lasts} {strength}: look {at}");
            }
        }
        // Noise has no pitch that holds most of it, and what is too soft is nothing.
        let mut beeps = Beeps::default();
        for at in 0..300 {
            beeps.look(&[if at % 16 < 8 { 1.0 } else { 0.01 }; PITCHES], true);
            assert!(!beeps.sounding());
        }
        let mut beeps = Beeps::default();
        for at in 0..300 {
            let mut strengths = vec![0.0; PITCHES];
            strengths[40] = if at % 16 < 8 { 0.001 } else { 0.0 };
            beeps.look(&strengths, false);
            assert!(!beeps.sounding());
        }
    }

    #[test]
    fn a_slip_of_one_look_does_not_break_a_row_and_a_new_pitch_starts_anew() {
        let mut beeps = Beeps::default();
        row(&mut beeps, 40, &[(8, 8); 3]);
        // The fourth beep, with one look in it in which something else was as loud.
        let fourth: Vec<bool> = (0..8)
            .map(|at| {
                if at == 4 {
                    beeps.look(&[0.07; PITCHES], true);
                    beeps.sounding()
                } else {
                    look(&mut beeps, 40, 1.0)
                }
            })
            .collect();
        assert_eq!(fourth, [false, true, true, true, false, true, true, true]);
        // Another pitch has to show its own row first, and the old row ends.
        let other = row(&mut beeps, 90, &[(8, 8); 5]);
        assert!(none(&other[..48]) && other[49..56].iter().all(|on| *on), "{other:?}");
    }

    #[test]
    fn a_row_goes_on_under_louder_music_and_ends_when_its_beeps_stay_away() {
        let mut beeps = Beeps::default();
        row(&mut beeps, 40, &[(10, 90); 4]);
        // Two more beeps, with music all over them that is three times as loud: they would
        // not begin a row, and they are still beeps of this one.
        let mut under = |on: bool| {
            let mut strengths = vec![0.12; PITCHES];
            strengths[40] = if on { 1.0 } else { 0.12 };
            beeps.look(&strengths, true);
            beeps.sounding()
        };
        for _ in 0..2 {
            let beep: Vec<bool> = (0..100).map(|at| under(at < 10)).collect();
            assert!(beep[..10].iter().all(|on| *on) && none(&beep[10..]), "{beep:?}");
        }
        // A note of the music at that pitch, at another time, is no beep.
        let note: Vec<bool> = (0..100).map(|at| under((40..50).contains(&at))).collect();
        assert!(none(&note), "{note:?}");
        // After three beeps that did not come the row is over, and a beep at its time is
        // the first of a new one.
        assert!(none(&row(&mut beeps, 40, &[(0, 300), (10, 90)])));
        // A beep of a row that does not end is a note that is held: it stops being felt, and
        // the row is over with it.
        let mut beeps = Beeps::default();
        row(&mut beeps, 40, &[(10, 90); 4]);
        let held = row(&mut beeps, 40, &[(0, 95), (100, 0)]);
        assert!(held[95..105].iter().all(|on| *on) && none(&held[115..]), "{held:?}");
        assert!(none(&row(&mut beeps, 40, &[(10, 85), (10, 90)])));
    }
}
