//! Play-mode game clock — pure logic, no egui/engine dependencies.
//!
//! A chess clock for engine-play mode: each side has a base time (seconds,
//! f64 for cheap per-frame subtraction) and an optional increment. The side
//! to move drains; a clock that reaches 0 is "flagged" and the game is over
//! (the app turns that into its existing `play_over` game-over flow).
//!
//! Design record: handoff.md "PLAY-MODE CLOCK — DESIGN SKETCH".

use shakmaty::Color;

/// A two-sided game clock. Seconds as f64: the app ticks it with wall-clock
/// deltas each frame (the `f5e78ea` lesson — frame-count-based time would be
/// untestable headlessly and wrong under jank).
#[derive(Debug, Clone, PartialEq)]
pub struct ClockState {
    /// Remaining seconds for White.
    pub white: f64,
    /// Remaining seconds for Black.
    pub black: f64,
    /// Seconds added to the mover's clock after each move (Fischer
    /// increment). 0 in v1 (the "+0" of 5+0/10+0); the field exists so a
    /// future +2/+5 is a data change, not a redesign.
    pub increment: f64,
}

impl ClockState {
    /// A clock with the given base time (seconds) per side and increment.
    pub fn new(base_secs: f64, increment: f64) -> Self {
        ClockState {
            white: base_secs,
            black: base_secs,
            increment: increment.max(0.0),
        }
    }

    /// Subtract `dt` seconds from `side`'s clock, clamped at 0 (a clock
    /// never goes negative — the flag is `0.0`, not a debt).
    pub fn tick(&mut self, side: Color, dt: f64) {
        let slot = if side == Color::White {
            &mut self.white
        } else {
            &mut self.black
        };
        *slot = (*slot - dt).max(0.0);
    }

    /// Add the increment to `side`'s clock (called after a move completes).
    /// Not wired in v1 (increment is always 0) — tested here so the future
    /// wiring is a one-line call, not a redesign.
    pub fn add_increment(&mut self, side: Color) {
        if self.increment <= 0.0 {
            return;
        }
        let slot = if side == Color::White {
            &mut self.white
        } else {
            &mut self.black
        };
        *slot += self.increment;
    }

    /// True when `side`'s clock has reached 0 (flag fall).
    pub fn flagged(&self, side: Color) -> bool {
        let remaining = if side == Color::White {
            self.white
        } else {
            self.black
        };
        remaining <= 0.0
    }

    /// The side's remaining time as `m:ss` (rounded DOWN — a player must
    /// never see 0:00 before their clock actually hit 0).
    pub fn format(&self, side: Color) -> String {
        let remaining = if side == Color::White {
            self.white
        } else {
            self.black
        };
        let whole = remaining.floor().max(0.0) as u64;
        format!("{}:{:02}", whole / 60, whole % 60)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tick_drains_only_the_side_to_move() {
        let mut c = ClockState::new(300.0, 0.0);
        c.tick(Color::White, 5.0);
        assert_eq!(c.white, 295.0);
        assert_eq!(c.black, 300.0, "the other side does not drain");
        c.tick(Color::Black, 10.0);
        assert_eq!(c.black, 290.0);
        assert_eq!(c.white, 295.0);
    }

    #[test]
    fn tick_clamps_at_zero() {
        let mut c = ClockState::new(1.0, 0.0);
        c.tick(Color::White, 5.0);
        assert_eq!(c.white, 0.0, "a clock never goes negative");
        assert!(c.flagged(Color::White));
        assert!(!c.flagged(Color::Black));
    }

    #[test]
    fn increment_adds_on_move() {
        let mut c = ClockState::new(300.0, 2.0);
        c.tick(Color::White, 10.0);
        c.add_increment(Color::White);
        assert_eq!(c.white, 292.0);
        assert_eq!(c.black, 300.0, "the increment is per-mover");
        // A zero increment is a no-op (the v1 "+0" case).
        let mut c0 = ClockState::new(300.0, 0.0);
        c0.add_increment(Color::White);
        assert_eq!(c0.white, 300.0);
    }

    #[test]
    fn format_is_m_ss_rounded_down() {
        let c = ClockState::new(300.0, 0.0);
        assert_eq!(c.format(Color::White), "5:00");
        let mut c = ClockState::new(65.9, 0.0);
        assert_eq!(c.format(Color::White), "1:05");
        c.tick(Color::White, 5.9); // 60.0 exactly
        assert_eq!(c.format(Color::White), "1:00");
        c.tick(Color::White, 100.0); // flags
        assert_eq!(c.format(Color::White), "0:00");
        // 10+0 renders as 10:00.
        let c10 = ClockState::new(600.0, 0.0);
        assert_eq!(c10.format(Color::Black), "10:00");
    }
}
