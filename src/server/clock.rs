//! The server's own clock.
//!
//! The server ticks at a fixed rate (`sys_tickrate`) using real time, independent of the
//! `Time<Virtual>` clock that the client manipulates (e.g. when pausing demos), and independent of
//! Bevy's `FixedMain` schedules, which other code in the same app may use with a different
//! timestep.

use std::time::Duration;

use bevy::{ecs::schedule::ScheduleLabel, prelude::*};

/// Runs at the start of every server tick, before [`ServerTick`]. Client messages are processed
/// here.
#[derive(ScheduleLabel, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServerPreTick;

/// Runs once per server tick.
#[derive(ScheduleLabel, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServerTick;

/// The default tick length (`sys_tickrate`).
pub const DEFAULT_TICK: Duration = Duration::from_millis(50);

/// The longest real-time step that will be fed into the server clock in a single update.
///
/// If the app stalls (e.g. while loading or when the window is dragged), the server would
/// otherwise try to catch up by running many ticks at once, which makes the stall worse.
const MAX_CATCH_UP: Duration = Duration::from_millis(250);

/// Tracks when the server should next tick.
#[derive(Resource, Debug, Clone)]
pub struct ServerClock {
    tick: Duration,
    accumulated: Duration,
    elapsed: Duration,
}

impl Default for ServerClock {
    fn default() -> Self {
        Self::new(DEFAULT_TICK)
    }
}

impl ServerClock {
    pub fn new(tick: Duration) -> Self {
        Self { tick, accumulated: Duration::ZERO, elapsed: Duration::ZERO }
    }

    /// The length of a single server tick.
    pub fn tick(&self) -> Duration {
        self.tick
    }

    /// Sets the length of a single server tick. Zero is ignored, as it would make the server tick
    /// forever.
    pub fn set_tick(&mut self, tick: Duration) {
        if tick.is_zero() {
            warn!("Ignoring server tick length of zero");
            return;
        }

        self.tick = tick;
    }

    /// The total amount of time simulated by the ticks that have run so far.
    pub fn elapsed(&self) -> Duration {
        self.elapsed
    }

    /// How long until the next tick is due.
    pub fn until_next_tick(&self) -> Duration {
        self.tick.saturating_sub(self.accumulated)
    }

    /// Feeds `delta` of real time into the clock.
    pub fn accumulate(&mut self, delta: Duration) {
        self.accumulated += delta.min(MAX_CATCH_UP);
    }

    /// Consumes one tick's worth of accumulated time, returning whether a tick is due.
    pub fn expend(&mut self) -> bool {
        if self.accumulated >= self.tick {
            self.accumulated -= self.tick;
            self.elapsed += self.tick;
            true
        } else {
            false
        }
    }
}

/// Runs [`ServerPreTick`] then [`ServerTick`] once per due tick.
pub fn run_server_ticks(world: &mut World) {
    let delta = world.resource::<Time<Real>>().delta();
    world.resource_mut::<ServerClock>().accumulate(delta);

    while world.resource_mut::<ServerClock>().expend() {
        world.run_schedule(ServerPreTick);
        world.run_schedule(ServerTick);
    }
}

pub(super) fn build(app: &mut App) {
    app.init_resource::<ServerClock>()
        .init_schedule(ServerPreTick)
        .init_schedule(ServerTick)
        .add_systems(
            RunFixedMainLoop,
            run_server_ticks.in_set(RunFixedMainLoopSystems::FixedMainLoop),
        );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whole_ticks_only() {
        let mut clock = ServerClock::new(Duration::from_millis(50));
        clock.accumulate(Duration::from_millis(30));
        assert!(!clock.expend());
        clock.accumulate(Duration::from_millis(30));
        assert!(clock.expend());
        assert!(!clock.expend());
        assert_eq!(clock.elapsed(), Duration::from_millis(50));
        assert_eq!(clock.until_next_tick(), Duration::from_millis(40));
    }

    #[test]
    fn catch_up_is_capped() {
        let mut clock = ServerClock::new(Duration::from_millis(50));
        clock.accumulate(Duration::from_secs(10));
        let mut ticks = 0;
        while clock.expend() {
            ticks += 1;
        }
        assert_eq!(ticks, 5);
    }

    #[test]
    fn zero_tick_ignored() {
        let mut clock = ServerClock::new(Duration::from_millis(50));
        clock.set_tick(Duration::ZERO);
        assert_eq!(clock.tick(), Duration::from_millis(50));
    }
}
