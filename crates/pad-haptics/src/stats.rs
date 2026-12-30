//! How much a sensor value moves during a stretch of time. Used to see, from the controller's
//! own stick and trigger readings, whether a motor is shaking it.

/// Running statistics of one 8-bit sensor value.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Axis {
    n: u32,
    min: u8,
    max: u8,
    sum: u64,
    sum_sq: u64,
    steps: u32,
    last: u8,
}

impl Axis {
    pub fn push(&mut self, value: u8) {
        if self.n == 0 {
            self.min = value;
            self.max = value;
        } else {
            self.min = self.min.min(value);
            self.max = self.max.max(value);
            if value != self.last {
                self.steps += 1;
            }
        }
        self.last = value;
        self.n += 1;
        self.sum += u64::from(value);
        self.sum_sq += u64::from(value) * u64::from(value);
    }

    /// Distance between the smallest and the largest value seen.
    pub fn span(&self) -> u8 {
        self.max - self.min
    }

    /// How many times the value differed from the one before.
    pub fn steps(&self) -> u32 {
        self.steps
    }

    pub fn mean(&self) -> f64 {
        if self.n == 0 { 0.0 } else { self.sum as f64 / f64::from(self.n) }
    }

    /// Standard deviation.
    pub fn spread(&self) -> f64 {
        if self.n == 0 {
            return 0.0;
        }
        let mean = self.mean();
        (self.sum_sq as f64 / f64::from(self.n) - mean * mean).max(0.0).sqrt()
    }

    /// Share of samples that differed from the one before, 0 to 1.
    pub fn restlessness(&self) -> f64 {
        if self.n < 2 { 0.0 } else { f64::from(self.steps) / f64::from(self.n - 1) }
    }

    /// Whether this stretch is clearly less calm than `quiet`: the value wanders over a wider
    /// range, or changes far more often.
    pub fn livelier_than(&self, quiet: &Axis) -> bool {
        if self.n < 4 || quiet.n < 4 {
            return false;
        }
        let wider = self.span() >= quiet.span().saturating_add(2);
        let busier = self.restlessness() >= quiet.restlessness() * 3.0 + 0.15;
        wider || busier
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn axis(values: &[u8]) -> Axis {
        let mut a = Axis::default();
        values.iter().for_each(|v| a.push(*v));
        a
    }

    #[test]
    fn measures_a_still_and_a_shaking_value() {
        let still = axis(&[128; 40]);
        assert_eq!((still.n, still.span(), still.steps()), (40, 0, 0));
        assert_eq!(still.mean(), 128.0);
        assert_eq!(still.spread(), 0.0);
        assert_eq!(still.restlessness(), 0.0);

        let shaking = axis(&[127, 129, 126, 130, 127, 129, 128, 130]);
        assert_eq!((shaking.span(), shaking.steps()), (4, 7));
        assert!((shaking.mean() - 128.25).abs() < 1e-9);
        assert!(shaking.spread() > 1.0);
        assert_eq!(shaking.restlessness(), 1.0);
        assert!(shaking.livelier_than(&still));
        assert!(!still.livelier_than(&shaking));
        assert!(!still.livelier_than(&still));
    }

    #[test]
    fn ordinary_sensor_noise_is_not_a_signal() {
        // One count of flicker now and then, before and during.
        let before = axis(&[128, 128, 129, 128, 128, 128, 129, 128, 128, 128]);
        let during = axis(&[128, 129, 128, 128, 128, 129, 128, 128, 129, 128]);
        assert!(!during.livelier_than(&before));
        // Too few samples say nothing.
        assert!(!axis(&[0, 255, 0]).livelier_than(&before));
        assert_eq!(Axis::default().span(), 0);
        assert_eq!(Axis::default().mean(), 0.0);
    }

    #[test]
    fn a_wider_swing_counts_even_when_slow() {
        let before = axis(&[128; 20]);
        let drift = axis(&[128, 128, 128, 128, 128, 130, 130, 130, 130, 130, 130, 130]);
        assert!(drift.livelier_than(&before));
    }
}
