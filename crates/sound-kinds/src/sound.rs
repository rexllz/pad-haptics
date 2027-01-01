//! Sound to the picture the model looks at: how much there is in 64 ranges of pitch, a
//! hundred times a second, in decibels.

use crate::math::{ln, widest};

/// Samples that one look at the pitches takes, and from one look to the next.
const SIZE: usize = 512;
pub const HOP: usize = 160;
/// Ranges of pitch, spaced as hearing is, from nothing to half the rate.
pub const RANGES: usize = 64;
const PITCHES: usize = SIZE / 2 + 1;
/// No range is told as more than this far below the loudest.
const DEPTH_DB: f32 = 120.0;
const LEAST: f32 = 1e-10;
/// Decibels in one step of the natural logarithm of a power.
const TO_DB: f32 = 10.0 / std::f32::consts::LN_10;

/// A transform of `SIZE` points.
struct Transform {
    /// For every step, from pairs to the whole, the turns of its half, side by side.
    turn: Vec<(Vec<f32>, Vec<f32>)>,
    order: Vec<usize>,
}

impl Transform {
    fn new() -> Transform {
        let bits = SIZE.trailing_zeros();
        let turn = |half: usize, part: fn(f64) -> f64| -> Vec<f32> {
            (0..half).map(|k| part(-std::f64::consts::PI * k as f64 / half as f64) as f32).collect()
        };
        Transform {
            turn: (0..bits).map(|step| (turn(1 << step, f64::cos), turn(1 << step, f64::sin))).collect(),
            order: (0..SIZE).map(|i| i.reverse_bits() >> (usize::BITS - bits)).collect(),
        }
    }

    #[inline(always)]
    fn run(&self, re: &mut [f32; SIZE], im: &mut [f32; SIZE]) {
        for (i, &j) in self.order.iter().enumerate() {
            if i < j {
                re.swap(i, j);
                im.swap(i, j);
            }
        }
        for (cos, sin) in &self.turn {
            let half = cos.len();
            for (re, im) in re.chunks_exact_mut(2 * half).zip(im.chunks_exact_mut(2 * half)) {
                let ((re_a, re_b), (im_a, im_b)) = (re.split_at_mut(half), im.split_at_mut(half));
                for k in 0..half {
                    let (x, y) = (re_b[k] * cos[k] - im_b[k] * sin[k], re_b[k] * sin[k] + im_b[k] * cos[k]);
                    (re_b[k], im_b[k]) = (re_a[k] - x, im_a[k] - y);
                    (re_a[k], im_a[k]) = (re_a[k] + x, im_a[k] + y);
                }
            }
        }
    }
}

pub struct Picture {
    transform: Transform,
    window: Vec<f32>,
    /// For every range the first pitch it takes from and how much of each from there on.
    ranges: Vec<(usize, Vec<f32>)>,
}

impl Picture {
    pub fn new(rate: u32) -> Picture {
        let top = f64::from(rate) / 2.0;
        let pitch = |mel: f64| 700.0 * (10f64.powf(mel / 2595.0) - 1.0);
        let highest = 2595.0 * (1.0 + top / 700.0).log10();
        let edges: Vec<f64> =
            (0..RANGES + 2).map(|i| pitch(highest * i as f64 / (RANGES + 1) as f64)).collect();
        let ranges = (0..RANGES)
            .map(|range| {
                let (low, peak, high) = (edges[range], edges[range + 1], edges[range + 2]);
                let share = |p: usize| {
                    let hz = top * p as f64 / (PITCHES - 1) as f64;
                    ((hz - low) / (peak - low)).min((high - hz) / (high - peak)).max(0.0) as f32
                };
                let first = (0..PITCHES).find(|p| share(*p) > 0.0).unwrap_or(0);
                (first, (first..PITCHES).map(share).take_while(|s| *s > 0.0).collect())
            })
            .collect();
        Picture {
            transform: Transform::new(),
            window: (0..SIZE)
                .map(|n| (0.5 - 0.5 * (std::f64::consts::TAU * n as f64 / SIZE as f64).cos()) as f32)
                .collect(),
            ranges,
        }
    }

    /// One row of `RANGES` for every `HOP` samples. Nothing for less sound than one look.
    pub fn of(&self, sound: &[f32]) -> Vec<f32> {
        let mut rows = Vec::new();
        if sound.len() > SIZE / 2 {
            rows_of(self, sound, &mut rows);
        }
        rows
    }

    #[inline(always)]
    fn rows(&self, sound: &[f32], rows: &mut Vec<f32>) {
        // The sound goes on before its start and after its end as in a mirror.
        let last = sound.len() as isize - 1;
        let at = |i: isize| {
            sound[if i < 0 {
                -i
            } else if i > last {
                2 * last - i
            } else {
                i
            } as usize]
        };
        rows.reserve((1 + sound.len() / HOP) * RANGES);
        let (mut re, mut im, mut power) = ([0.0; SIZE], [0.0; SIZE], [0.0f32; PITCHES]);
        for row in 0..1 + sound.len() / HOP {
            let from = (row * HOP) as isize - (SIZE / 2) as isize;
            for (n, (re, window)) in re.iter_mut().zip(&self.window).enumerate() {
                *re = at(from + n as isize) * window;
            }
            im.fill(0.0);
            self.transform.run(&mut re, &mut im);
            for (p, power) in power.iter_mut().enumerate() {
                *power = re[p] * re[p] + im[p] * im[p];
            }
            let mut sums = [0.0f32; RANGES];
            for (sum, (first, shares)) in sums.iter_mut().zip(&self.ranges) {
                *sum = shares.iter().zip(&power[*first..]).map(|(share, power)| share * power).sum();
            }
            rows.extend(sums.iter().map(|sum| TO_DB * ln(sum.max(LEAST))));
        }
        let floor = rows.iter().copied().fold(f32::MIN, f32::max) - DEPTH_DB;
        rows.iter_mut().for_each(|db| *db = db.max(floor));
    }
}

widest!(
    /// [`Picture::rows`] with the widest registers there are.
    rows_of(picture: &Picture, sound: &[f32], rows: &mut Vec<f32>) => Picture::rows
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_transform_finds_a_tone_where_it_is() {
        let transform = Transform::new();
        let (mut re, mut im) = ([0.0; SIZE], [0.0; SIZE]);
        for (n, x) in re.iter_mut().enumerate() {
            *x = (std::f32::consts::TAU * 37.0 * n as f32 / SIZE as f32).cos() + 0.25;
        }
        transform.run(&mut re, &mut im);
        for p in 0..SIZE / 2 {
            let size = (re[p] * re[p] + im[p] * im[p]).sqrt();
            let expected = if p == 37 {
                SIZE as f32 / 2.0
            } else if p == 0 {
                SIZE as f32 / 4.0
            } else {
                0.0
            };
            assert!((size - expected).abs() < 0.01, "pitch {p}: {size}");
        }
    }

    #[test]
    fn a_tone_is_in_its_range_and_a_hundred_rows_make_a_second() {
        let picture = Picture::new(16_000);
        // 1 kHz is in the range that peaks nearest to it.
        let sound: Vec<f32> =
            (0..16_000).map(|n| (std::f32::consts::TAU * 1000.0 * n as f32 / 16_000.0).sin()).collect();
        let rows = picture.of(&sound);
        assert_eq!(rows.len(), 101 * RANGES);
        let row = &rows[50 * RANGES..51 * RANGES];
        let loudest = (0..RANGES).max_by(|a, b| row[*a].total_cmp(&row[*b])).unwrap();
        let peak = |range: usize| 700.0 * (10f64.powf(2840.023 * (range + 1) as f64 / 65.0 / 2595.0) - 1.0);
        assert!((peak(loudest) - 1000.0).abs() < 60.0, "range {loudest} peaks at {}", peak(loudest));
        // A pure tone of full scale: the window takes half, 256 points, squared.
        assert!((row[loudest] - 10.0 * (128.0f32 * 128.0).log10()).abs() < 3.0, "{}", row[loudest]);
        // Far from the tone there is next to nothing, and silence is told as the floor.
        assert!(row[RANGES - 1] < row[loudest] - 80.0);
        assert!(picture.of(&[0.0; 4000]).iter().all(|db| *db == -100.0));
        assert!(picture.of(&[0.0; 100]).is_empty());
    }
}
