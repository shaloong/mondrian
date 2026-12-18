//! Execution-only implicit Transition function. No author keys or state store.
use super::*;

pub(super) struct Progress {
    frame: f64,
    duration: f64,
    progress: f64,
}

impl Progress {
    pub fn new(frame: f64, duration: f64, progress: f64) -> Result<Self, OpenFxHostError> {
        if !frame.is_finite()
            || !duration.is_finite()
            || duration <= 0.
            || !duration.recip().is_finite()
            || !progress.is_finite()
            || !(0.0..=1.0).contains(&progress)
        {
            return Err(invalid("invalid implicit Transition time function"));
        }
        Ok(Self { frame, duration, progress })
    }

    fn unclamped(&self, frame: f64) -> f64 {
        // Keep the exact current author ratio as the anchor. Reconstructing two
        // large absolute endpoints would lose both the current value and short
        // transition durations on the SDK's double-valued native time grid.
        self.progress + (frame - self.frame) / self.duration
    }

    pub fn value(&self, frame: f64) -> f64 {
        self.unclamped(frame).clamp(0., 1.)
    }

    pub fn derivative(&self, frame: f64) -> f64 {
        let value = self.unclamped(frame);
        if value > 0. && value < 1. {
            self.duration.recip()
        } else {
            0.
        }
    }

    pub fn integral(&self, start: f64, end: f64) -> Result<f64, c_int> {
        if start > end {
            return self.integral(end, start).map(|value| -value);
        }
        let a = self.unclamped(start);
        let b = self.unclamped(end);
        let value = if start == end || b <= 0. {
            0.
        } else if a >= 1. {
            end - start
        } else {
            let ramp_length = if a >= 0. && b <= 1. {
                // Avoid subtracting two almost-equal progress values.
                end - start
            } else if a < 0. && b <= 1. {
                (end - self.frame) + self.progress * self.duration
            } else if a >= 0. {
                (self.frame - start) + (1. - self.progress) * self.duration
            } else {
                self.duration
            };
            let ramp = ramp_length * (a.clamp(0., 1.) * 0.5 + b.clamp(0., 1.) * 0.5);
            let tail = if b > 1. {
                let offset = (1. - self.progress) * self.duration;
                let delta = end - self.frame;
                if delta.is_finite() {
                    delta - offset
                } else {
                    end - (self.frame + offset)
                }
            } else {
                0.
            };
            ramp + tail
        };
        if value.is_finite() {
            Ok(value)
        } else {
            Err(11)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_function_keeps_time_values_calculus_and_empty_author_keys() {
        let binding = OpenFxParameterBinding::transition_progress(10., 4., 0.25);
        let query = QueryContext::prepare(&binding, 1).unwrap();
        for (time, value) in [
            (8., 0.),
            (9., 0.),
            (10., 0.25),
            (11., 0.5),
            (13., 1.),
            (14., 1.),
        ] {
            assert_eq!(
                query.value_at(time).unwrap(),
                OpenFxParameterValue::Double(value)
            );
        }
        assert_eq!(query.answer(1, 10., 0., 0, 0).unwrap().1.value[0], 0.25);
        assert_eq!(query.answer(1, 8., 0., 0, 0).unwrap().1.value[0], 0.);
        for (start, end, area) in [
            (8., 14., 3.),
            (10., 11., 0.375),
            (8., 10., 0.125),
            (13., 14., 1.),
            (14., 8., -3.),
            (10., 10., 0.),
        ] {
            assert_eq!(query.answer(2, start, end, 0, 0).unwrap().1.value[0], area);
        }
        assert_eq!(query.answer(3, 0., 0., 0, 0).unwrap().1.key_count, 0);
        assert!(query.answer(4, 0., 0., 0, 0).is_err());
    }

    #[test]
    fn native_time_precision_keeps_anchor_and_small_local_intervals() {
        let anchor = (1_u64 << f64::MANTISSA_DIGITS) as f64;
        let progress = Progress::new(anchor, 1., 0.5).unwrap();
        assert_eq!(progress.value(anchor), 0.5);
        assert_eq!(progress.integral(anchor, anchor + 2.).unwrap(), 1.875);
        assert_eq!(progress.integral(anchor - 2., anchor).unwrap(), 0.125);
        let slow = Progress::new(0., 1e16, 0.5).unwrap();
        let area = slow.integral(0., 1.).unwrap();
        assert!(
            (0.49..0.51).contains(&area),
            "a small interval retains its local area"
        );
        let far = Progress::new(-f64::MAX, f64::MAX, 0.).unwrap();
        assert_eq!(
            far.integral(f64::MAX * 0.5, f64::MAX).unwrap(),
            f64::MAX * 0.5
        );
    }

    #[test]
    fn invalid_function_fields_and_parameter_kinds_refuse() {
        for (frame, duration, value) in [
            (f64::NAN, 1., 0.),
            (0., 0., 0.),
            (0., -1., 0.),
            (0., f64::INFINITY, 0.),
            (0., f64::from_bits(1), 0.),
            (0., 1., -0.1),
            (0., 1., 1.1),
        ] {
            assert!(Progress::new(frame, duration, value).is_err());
        }
        let mut binding = OpenFxParameterBinding::transition_progress(0., 1., 0.5);
        binding.value = OpenFxParameterValue::Boolean(false);
        assert!(QueryContext::prepare(&binding, 1).is_err());
    }
}
