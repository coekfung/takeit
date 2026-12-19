use std::time::{Duration, Instant};

const DIM_FADE_DURATION: Duration = Duration::from_millis(100);

#[derive(Clone, Copy)]
pub(super) enum Fade {
    In { started: Instant },
    Idle,
    Out { started: Instant, from: f32 },
}

impl Fade {
    pub(super) fn start_in(now: Instant) -> Self {
        Self::In { started: now }
    }

    pub(super) fn start_out(&mut self, now: Instant) -> bool {
        let from = self.sample(now);
        if from <= 0.0 {
            return false;
        }
        *self = Self::Out { started: now, from };
        true
    }

    pub(super) fn sample(&mut self, now: Instant) -> f32 {
        match *self {
            Self::In { started } => {
                let t = progress(now.saturating_duration_since(started), DIM_FADE_DURATION);
                if t >= 1.0 {
                    *self = Self::Idle;
                    1.0
                } else {
                    let inv = 1.0 - t;
                    1.0 - inv * inv
                }
            }
            Self::Idle => 1.0,
            Self::Out { started, from } => {
                let duration = DIM_FADE_DURATION.mul_f32(from);
                let t = progress(now.saturating_duration_since(started), duration);
                if t >= 1.0 {
                    0.0
                } else {
                    let inv = 1.0 - t;
                    from * inv * inv
                }
            }
        }
    }

    pub(super) fn is_animating(self) -> bool {
        !matches!(self, Self::Idle)
    }

    pub(super) fn is_closing(self) -> bool {
        matches!(self, Self::Out { .. })
    }
}

fn progress(elapsed: Duration, duration: Duration) -> f32 {
    let total = duration.as_secs_f32();
    if total <= 0.0 {
        return 1.0;
    }
    (elapsed.as_secs_f32() / total).clamp(0.0, 1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fade_in_reaches_idle_and_out_interpolates_from_current_opacity() {
        let t0 = Instant::now();
        let mut fade = Fade::start_in(t0);

        assert_eq!(fade.sample(t0), 0.0);
        let mid = fade.sample(t0 + Duration::from_millis(50));
        assert!((mid - 0.75).abs() < 1e-4);
        assert!(fade.is_animating());

        // Interrupt mid-fade-in and verify continuous fade-out over proportional duration.
        let mut out = fade;
        let t_cancel = t0 + Duration::from_millis(50);
        assert!(out.start_out(t_cancel));
        assert!((out.sample(t_cancel) - mid).abs() < 1e-4);
        let out_mid = out.sample(t_cancel + Duration::from_millis(37));
        assert!(out_mid > 0.0 && out_mid < mid);
        assert_eq!(out.sample(t_cancel + Duration::from_millis(75)), 0.0);

        // Full fade-in transitions to Idle.
        assert_eq!(fade.sample(t0 + DIM_FADE_DURATION), 1.0);
        assert!(!fade.is_animating());
    }
}
