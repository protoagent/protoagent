//! Fractional accumulator for smooth wheel and trackpad scrolling (no iced).

/// Default wheel notch step (used by `persist::default_ctrl_scroll`).
pub const DEFAULT_WHEEL_LINES: u32 = 10;

/// Baseline wheel notch step used as the 1× reference when scaling pixel-based trackpad deltas.
pub const BASELINE_WHEEL_LINES: f32 = DEFAULT_WHEEL_LINES as f32;

/// Cumulative trackpad pixel travel required for one `Ctrl/Cmd + wheel` zoom step.
pub const ZOOM_WHEEL_PX: f32 = 48.0;

const EPS: f32 = 1e-5;
const MAX_STEPS_PER_PUSH: f32 = 10_000.0;

/// Accumulates fractional scroll deltas until whole steps are ready.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct ScrollAccum {
    remainder: f32,
}

impl ScrollAccum {
    /// Adds `delta` and returns the whole signed steps crossed, retaining the remainder.
    ///
    /// Non-finite or zero deltas are ignored without clearing the buffered remainder.
    /// Reversing direction clears any stale remainder in the opposite direction.
    pub fn push(&mut self, delta: f32) -> i32 {
        if !delta.is_finite() || delta == 0.0 {
            return 0;
        }
        if self.remainder != 0.0 && self.remainder.signum() != delta.signum() {
            self.remainder = 0.0;
        }
        self.remainder += delta;
        let mag = self.remainder.abs();
        if mag + EPS >= 1.0 {
            let sign = self.remainder.signum();
            let raw_whole = (mag + EPS).trunc();
            let steps = (raw_whole.min(MAX_STEPS_PER_PUSH) as i32) * (sign as i32);
            let rem = (mag - raw_whole).max(0.0);
            self.remainder = if rem < EPS || raw_whole > MAX_STEPS_PER_PUSH {
                0.0
            } else {
                rem * sign
            };
            return steps;
        }
        0
    }

    /// Discards any buffered fractional remainder.
    pub fn reset(&mut self) {
        self.remainder = 0.0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accumulates_gentle_deltas_without_remainder() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(0.25), 0);
        assert_eq!(acc.push(0.25), 0);
        assert_eq!(acc.push(0.25), 0);
        assert_eq!(acc.push(0.25), 1);
        assert_eq!(acc.remainder, 0.0);
    }

    #[test]
    fn preserves_carry_across_steps() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(0.3), 0);
        assert_eq!(acc.push(0.3), 0);
        assert_eq!(acc.push(0.3), 0);
        assert_eq!(acc.push(0.3), 1);
        assert!((acc.remainder - 0.2).abs() < 1e-5);
        assert_eq!(acc.push(0.8), 1);
        assert_eq!(acc.remainder, 0.0);
    }

    #[test]
    fn handles_ulp_underflow_on_repeated_fractions() {
        let mut acc = ScrollAccum::default();
        let step = 1.0_f32 / 11.0;
        let mut total = 0;
        for _ in 0..11 {
            total += acc.push(step);
        }
        assert_eq!(total, 1);
        assert_eq!(acc.remainder, 0.0);
    }

    #[test]
    fn direction_reversal_clears_stale_remainder() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(0.8), 0);
        assert_eq!(acc.push(-0.3), 0);
        assert!((acc.remainder + 0.3).abs() < 1e-5);
        assert_eq!(acc.push(-0.7), -1);
        assert_eq!(acc.remainder, 0.0);
    }

    #[test]
    fn ignores_zero_and_non_finite_without_clearing() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(0.6), 0);
        for bad in [0.0, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            assert_eq!(acc.push(bad), 0);
        }
        assert!((acc.remainder - 0.6).abs() < 1e-5);
        assert_eq!(acc.push(0.4), 1);
    }

    #[test]
    fn multi_step_bursts_and_reset() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(3.7), 3);
        assert!((acc.remainder - 0.7).abs() < 1e-5);
        assert_eq!(acc.push(-2.6), -2);
        assert!((acc.remainder + 0.6).abs() < 1e-5);
        acc.reset();
        assert_eq!(acc.remainder, 0.0);
    }

    #[test]
    fn clamps_extreme_bursts_without_leaving_large_remainder() {
        let mut acc = ScrollAccum::default();
        assert_eq!(acc.push(25_000.0), 10_000);
        assert_eq!(acc.remainder, 0.0);
        assert_eq!(acc.push(0.1), 0);

        acc.reset();
        assert_eq!(acc.push(-25_000.0), -10_000);
        assert_eq!(acc.remainder, 0.0);
        assert_eq!(acc.push(-0.1), 0);
    }
}
