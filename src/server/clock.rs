//! The server's own clock.
//!
//! The server ticks at a fixed rate (`sv_mintic`) using real time, independent of the
//! `Time<Virtual>` clock that the client manipulates (e.g. when pausing demos), and independent of
//! Bevy's `FixedMain` schedules, which other code in the same app may use with a different
//! timestep.
//!
//! Each tick steps the game. Snapshots of the game are sent to clients less often
//! (`sys_ticrate`).

use std::time::Duration;

use bevy::{ecs::schedule::ScheduleLabel, prelude::*};

/// Runs at the start of every server tick, before [`ServerTick`]. Client messages are processed
/// here.
#[derive(ScheduleLabel, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServerPreTick;

/// Runs once per server tick.
#[derive(ScheduleLabel, Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ServerTick;

/// The default tick length (`sv_mintic`): 72 Hz, the frame rate cap of a local game in Quake.
///
/// Longer ticks change how the game plays, e.g. players don't jump as high.
pub const DEFAULT_TICK: Duration = Duration::from_nanos(13_888_889);

/// The longest real-time step that will be fed into the server clock in a single update.
///
/// If the app stalls (e.g. while loading or when the window is dragged), the server would
/// otherwise try to catch up by running many ticks at once, which makes the stall worse. Like
/// Quake's limit on the length of a frame, this is 100 ms (but never less than a tick).
const MAX_CATCH_UP: Duration = Duration::from_millis(100);

/// Tracks when the server should next tick, and when it should next send a snapshot.
#[derive(Resource, Debug, Clone)]
pub struct ServerClock {
    tick: Duration,
    accumulated: Duration,
    elapsed: Duration,
    snapshot_interval: Duration,
    since_snapshot: Duration,
}

impl Default for ServerClock {
    fn default() -> Self {
        Self::new(DEFAULT_TICK)
    }
}

impl ServerClock {
    pub fn new(tick: Duration) -> Self {
        Self {
            tick,
            accumulated: Duration::ZERO,
            elapsed: Duration::ZERO,
            snapshot_interval: Duration::ZERO,
            since_snapshot: Duration::ZERO,
        }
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

    /// Sets the time between snapshots. Zero sends one every tick.
    pub fn set_snapshot_interval(&mut self, interval: Duration) {
        self.snapshot_interval = interval;
    }

    /// Returns whether a snapshot is due, and if so, starts waiting for the next one.
    ///
    /// Time past the interval counts towards the next one, so that snapshots are sent at the right
    /// rate on average even if the interval isn't a whole number of ticks.
    pub fn take_snapshot_due(&mut self) -> bool {
        if self.tick >= self.snapshot_interval {
            return true;
        }

        if self.since_snapshot < self.snapshot_interval {
            return false;
        }

        // Only the remainder is kept, so that there's never a burst of snapshots to catch up.
        let remainder = self
            .since_snapshot
            .as_nanos()
            .checked_rem(self.snapshot_interval.as_nanos())
            .unwrap_or(0);
        self.since_snapshot = Duration::from_nanos(remainder as u64);

        true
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
        self.accumulated += delta.min(MAX_CATCH_UP.max(self.tick));
    }

    /// Consumes one tick's worth of accumulated time, returning whether a tick is due.
    pub fn expend(&mut self) -> bool {
        if self.accumulated >= self.tick {
            self.accumulated -= self.tick;
            self.elapsed += self.tick;
            self.since_snapshot += self.tick;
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
        assert_eq!(ticks, 2);
    }

    #[test]
    fn ticks_longer_than_the_cap_still_run_on_time() {
        let mut clock = ServerClock::new(Duration::from_millis(200));
        clock.accumulate(Duration::from_millis(200));
        assert!(clock.expend());
    }

    /// Runs `ticks` ticks, returning how many of them had a snapshot due.
    fn count_snapshots(clock: &mut ServerClock, ticks: usize) -> usize {
        (0..ticks)
            .filter(|_| {
                clock.accumulate(clock.tick());
                assert!(clock.expend());
                clock.take_snapshot_due()
            })
            .count()
    }

    #[test]
    fn zero_snapshot_interval_sends_every_tick() {
        let mut clock = ServerClock::default();
        clock.set_snapshot_interval(Duration::ZERO);
        assert_eq!(count_snapshots(&mut clock, 72), 72);
    }

    #[test]
    fn zero_tick_ignored() {
        let mut clock = ServerClock::new(Duration::from_millis(50));
        clock.set_tick(Duration::ZERO);
        assert_eq!(clock.tick(), Duration::from_millis(50));
    }
}
