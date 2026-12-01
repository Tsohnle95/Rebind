//! Fixed-stop motion segmentation for measurement.
//!
//! A pass is one traversal between two rigid stops, detected as a direction
//! reversal after a minimum meaningful travel. Speed does not affect raw HID
//! counts, so with identical stops each pass covers the same distance and the
//! per-pass count variance exposes setup mistakes instead of hiding them.

/// Segments a stream of signed X deltas into completed passes.
#[derive(Debug, Clone)]
pub struct PassCounter {
    passes: Vec<i64>,
    direction: i32,
    segment: i64,
    min_segment: i64,
    max_passes: usize,
}

impl PassCounter {
    pub fn new(min_segment: i64, max_passes: usize) -> Self {
        Self {
            passes: Vec::with_capacity(max_passes),
            direction: 0,
            segment: 0,
            min_segment: min_segment.max(1),
            max_passes: max_passes.max(1),
        }
    }

    /// Feed one report's X delta. Zero deltas are ignored.
    pub fn push_dx(&mut self, dx: i32) {
        if self.is_finished() || dx == 0 {
            return;
        }
        let sign = dx.signum();
        let magnitude = i64::from(dx.abs());

        if self.direction == 0 {
            self.direction = sign;
            self.segment = magnitude;
            return;
        }

        if sign == self.direction {
            self.segment += magnitude;
            return;
        }

        // Direction change: close the segment only if it is a real traversal.
        if self.segment >= self.min_segment {
            self.passes.push(self.segment);
            self.segment = 0;
            self.direction = sign;
            if self.is_finished() {
                return;
            }
            self.segment = magnitude;
        } else {
            // Jitter or a false turn; restart the current traverse.
            self.direction = sign;
            self.segment = magnitude;
        }
    }

    pub fn is_finished(&self) -> bool {
        self.passes.len() >= self.max_passes
    }

    pub fn passes(&self) -> &[i64] {
        &self.passes
    }

    /// Mean, population standard deviation, and coefficient of variation (%)
    /// of the completed passes.
    pub fn stats(&self) -> Option<PassStats> {
        stats_of(&self.passes)
    }
}

/// Mean, population standard deviation and coefficient of variation for a
/// series of measured passes. Used by both the stop counter and the on-screen
/// guided measurement.
pub fn stats_of(values: &[i64]) -> Option<PassStats> {
    if values.is_empty() {
        return None;
    }
    let n = values.len() as f64;
    let mean = values.iter().sum::<i64>() as f64 / n;
    let variance = values
        .iter()
        .map(|value| {
            let delta = *value as f64 - mean;
            delta * delta
        })
        .sum::<f64>()
        / n;
    let stddev = variance.sqrt();
    Some(PassStats {
        mean,
        stddev,
        cv_percent: if mean > 0.0 {
            stddev / mean * 100.0
        } else {
            0.0
        },
        total: values.iter().sum(),
        count: values.len(),
    })
}

/// Verdict for a two-window DPI comparison. The ratio is the decision input;
/// per-window CV only labels a pass as noisy.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DpiVerdict {
    Pass { noisy: bool },
    NoDoubling,
    Inconclusive,
}

pub fn dpi_ratio_verdict(ratio: f64, cv_first: f64, cv_second: f64) -> DpiVerdict {
    let noisy = cv_first > 12.0 || cv_second > 12.0;
    if (1.80..=2.20).contains(&ratio) || (0.45..=0.55).contains(&ratio) {
        DpiVerdict::Pass { noisy }
    } else if (0.85..=1.18).contains(&ratio) {
        DpiVerdict::NoDoubling
    } else {
        DpiVerdict::Inconclusive
    }
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct PassStats {
    pub mean: f64,
    pub stddev: f64,
    pub cv_percent: f64,
    pub total: i64,
    pub count: usize,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn feed(counter: &mut PassCounter, dx: i32, times: usize) {
        for _ in 0..times {
            counter.push_dx(dx);
        }
    }

    #[test]
    fn equal_traversals_produce_equal_passes() {
        let mut counter = PassCounter::new(100, 2);
        feed(&mut counter, 100, 5); // 500 right
        feed(&mut counter, -100, 5); // reversal -> pass 1; 500 left
        feed(&mut counter, 100, 5); // reversal -> pass 2; current segment starts
        assert!(counter.is_finished());
        assert_eq!(counter.passes(), &[500, 500]);
        let stats = counter.stats().unwrap();
        assert_eq!(stats.count, 2);
        assert!((stats.mean - 500.0).abs() < f64::EPSILON);
        assert_eq!(stats.cv_percent, 0.0);
    }

    #[test]
    fn jitter_below_the_threshold_does_not_create_passes() {
        let mut counter = PassCounter::new(200, 2);
        for _ in 0..10 {
            counter.push_dx(50);
            counter.push_dx(-2);
            counter.push_dx(1);
        }
        assert!(counter.passes().is_empty());
        assert!(!counter.is_finished());
    }

    #[test]
    fn unfinished_traverse_is_not_counted() {
        let mut counter = PassCounter::new(100, 3);
        feed(&mut counter, 100, 2); // 200 right
        feed(&mut counter, -100, 2); // pass 1 (200), 200 left
        feed(&mut counter, 100, 2); // pass 2 (200), 200 right, no reversal
        assert_eq!(counter.passes(), &[200, 200]);
        assert!(!counter.is_finished());
    }

    #[test]
    fn dpi_verdict_uses_the_ratio_and_only_labels_noise() {
        assert_eq!(
            dpi_ratio_verdict(2.0, 5.0, 6.0),
            DpiVerdict::Pass { noisy: false }
        );
        assert_eq!(
            dpi_ratio_verdict(0.5, 5.0, 6.0),
            DpiVerdict::Pass { noisy: false }
        );
        assert_eq!(
            dpi_ratio_verdict(1.95, 15.0, 4.0),
            DpiVerdict::Pass { noisy: true }
        );
        assert_eq!(
            dpi_ratio_verdict(0.47, 4.0, 20.0),
            DpiVerdict::Pass { noisy: true }
        );
        assert_eq!(dpi_ratio_verdict(1.0, 2.0, 2.0), DpiVerdict::NoDoubling);
        assert_eq!(dpi_ratio_verdict(1.5, 2.0, 2.0), DpiVerdict::Inconclusive);
        assert_eq!(dpi_ratio_verdict(2.3, 2.0, 2.0), DpiVerdict::Inconclusive);
        assert_eq!(dpi_ratio_verdict(0.44, 2.0, 2.0), DpiVerdict::Inconclusive);
    }

    #[test]
    fn differing_pass_lengths_are_visible_in_the_cv() {
        let mut counter = PassCounter::new(100, 2);
        feed(&mut counter, 100, 10); // 1000 right
        feed(&mut counter, -100, 8); // reversal records 1000; 800 left
        feed(&mut counter, 100, 1); // reversal records 800; done
        let stats = counter.stats().unwrap();
        assert_eq!(stats.count, 2);
        assert!((stats.mean - 900.0).abs() < 1e-9);
        assert!(stats.cv_percent > 10.0, "cv={}", stats.cv_percent);
    }
}
