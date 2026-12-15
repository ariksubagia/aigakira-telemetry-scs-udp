#![forbid(unsafe_code)]
//! Time spent above a speed ceiling, measured on every game frame, so short
//! spikes between two datagrams are not missed.
//!
//! All counters only grow during a game session; a receiver takes the
//! difference between the start and the end of a job.

/// Longest step one frame may add, so a stall or a clock jump cannot count as
/// minutes of speeding.
const MAX_STEP_US: u64 = 1_000_000;

/// Turns the SDK frame time (which stands still while paused) into steps.
#[derive(Clone, Copy, Debug, Default)]
pub struct FrameClock {
    last_us: Option<u64>,
}

impl FrameClock {
    /// Microseconds since the previous frame; 0 after a timer restart.
    pub fn step(&mut self, now_us: u64, restarted: bool) -> u64 {
        let last = self.last_us.replace(now_us);
        match last {
            Some(last) if !restarted => now_us.saturating_sub(last).min(MAX_STEP_US),
            _ => 0,
        }
    }
}

/// What counts as overspeed. Cars (ATS car jobs) have their own ceiling.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Limits {
    ceiling_ms: f32,
    car_ceiling_ms: f32,
    grace_us: u64,
}

impl Limits {
    #[allow(clippy::cast_possible_truncation)] // f32 is plenty for a speed
    pub fn new(ceiling_ms: f64, car_ceiling_ms: f64, grace_s: f64) -> Self {
        let grace = std::time::Duration::try_from_secs_f64(grace_s).unwrap_or_default();
        Self {
            ceiling_ms: ceiling_ms as f32,
            car_ceiling_ms: car_ceiling_ms as f32,
            grace_us: u64::try_from(grace.as_micros()).unwrap_or(u64::MAX),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Overspeed {
    /// 0 = not measured.
    pub ceiling_ms: f32,
    pub grace_us: u64,
    /// Current uninterrupted stretch above the ceiling.
    pub run_us: u64,
    /// All time above the ceiling.
    pub total_us: u64,
    /// Only stretches of at least the grace time, each counted in full.
    pub counted_us: u64,
    /// Highest speed of the session.
    pub max_ms: f32,
}

impl Overspeed {
    pub const fn new(ceiling_ms: f32, grace_us: u64) -> Self {
        Self { ceiling_ms, grace_us, run_us: 0, total_us: 0, counted_us: 0, max_ms: 0.0 }
    }

    /// Totals stay; a running stretch starts again if something changed.
    pub fn set_limits(&mut self, limits: &Limits, car: bool) {
        let ceiling_ms = if car { limits.car_ceiling_ms } else { limits.ceiling_ms };
        if self.ceiling_ms != ceiling_ms || self.grace_us != limits.grace_us {
            self.ceiling_ms = ceiling_ms;
            self.grace_us = limits.grace_us;
            self.run_us = 0;
        }
    }

    pub fn update(&mut self, speed_ms: f32, step_us: u64) {
        if step_us == 0 {
            return;
        }
        // Reversing counts the same; NaN compares false everywhere below.
        let speed = speed_ms.abs();
        if speed.is_finite() && speed > self.max_ms {
            self.max_ms = speed;
        }
        if !(self.ceiling_ms > 0.0 && speed.is_finite() && speed > self.ceiling_ms) {
            self.run_us = 0;
            return;
        }
        let before = self.run_us;
        self.run_us = before.saturating_add(step_us);
        self.total_us = self.total_us.saturating_add(step_us);
        if self.run_us >= self.grace_us {
            // Crossing the grace time counts the whole stretch so far.
            let add = if before >= self.grace_us { step_us } else { self.run_us };
            self.counted_us = self.counted_us.saturating_add(add);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const S: u64 = 1_000_000;
    const CEILING: f32 = 100.0 / 3.6;

    fn drive(o: &mut Overspeed, kmh: f32, tenths: u64) {
        for _ in 0..tenths {
            o.update(kmh / 3.6, S / 10);
        }
    }

    #[test]
    fn new_limits_keep_the_totals_and_cars_have_their_own() {
        let limits = Limits::new(100.0 / 3.6, 120.0 / 3.6, 10.0);
        let mut o = Overspeed::new(0.0, 0);
        o.set_limits(&limits, false);
        drive(&mut o, 110.0, 120);
        assert_eq!(o.counted_us, 12 * S);
        o.set_limits(&limits, true);
        drive(&mut o, 110.0, 120);
        assert_eq!(o.counted_us, 12 * S);
        drive(&mut o, 130.0, 50);
        o.set_limits(&limits, true);
        drive(&mut o, 130.0, 50);
        assert_eq!(o.counted_us, 22 * S);
    }

    #[test]
    fn stretch_under_the_grace_is_ignored() {
        let mut o = Overspeed::new(CEILING, 10 * S);
        for _ in 0..5 {
            drive(&mut o, 110.0, 99);
            drive(&mut o, 90.0, 1);
        }
        assert_eq!(o.counted_us, 0);
        assert_eq!(o.total_us, 5 * 99 * S / 10);
    }

    #[test]
    fn ten_seconds_count_in_full_and_keep_counting() {
        let mut o = Overspeed::new(CEILING, 10 * S);
        drive(&mut o, 110.0, 100);
        assert_eq!(o.counted_us, 10 * S);
        drive(&mut o, 110.0, 25);
        assert_eq!(o.counted_us, 12 * S + S / 2);
        drive(&mut o, 80.0, 10);
        assert_eq!((o.run_us, o.counted_us), (0, 12 * S + S / 2));
    }

    #[test]
    fn exactly_at_the_ceiling_is_fine_and_reverse_counts() {
        let mut o = Overspeed::new(CEILING, 0);
        o.update(CEILING, S);
        assert_eq!(o.total_us, 0);
        o.update(-40.0, S);
        assert_eq!((o.total_us, o.counted_us, o.max_ms), (S, S, 40.0));
    }

    #[test]
    fn bad_numbers_never_count() {
        let mut o = Overspeed::new(CEILING, 0);
        for v in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            o.update(v, S);
        }
        assert_eq!(o, Overspeed::new(CEILING, 0));
        let mut o = Overspeed::new(f32::NAN, 0);
        o.update(50.0, u64::MAX);
        assert_eq!(o.total_us, 0);
        let mut o = Overspeed::new(CEILING, 0);
        o.update(50.0, u64::MAX);
        o.update(50.0, u64::MAX);
        assert_eq!(o.total_us, u64::MAX);
    }

    #[test]
    fn clock_survives_restart_jump_back_and_stall() {
        let mut c = FrameClock::default();
        assert_eq!(c.step(5 * S, false), 0);
        assert_eq!(c.step(5 * S + 16_000, false), 16_000);
        assert_eq!(c.step(900 * S, false), MAX_STEP_US);
        assert_eq!(c.step(10, false), 0);
        assert_eq!(c.step(20, true), 0);
        assert_eq!(c.step(50, false), 30);
    }
}
