//! The elevator's door: how far open it stands for the walks through it.

use std::time::{Duration, SystemTime};

/// How long the door takes to open, and to shut. 200 ms feels snappy without
/// being abrupt.
pub(crate) const TRANSITION_MS: u64 = 200;

/// While the elevator is open for one walk that begins or ends at it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct DoorWindow {
    opens_at: SystemTime,
    open_ms: u64,
}

impl DoorWindow {
    /// The most of one walk the door stands open for, so that a slow walker
    /// doesn't hold it all its way. No agent's walk out lasts longer
    /// ([`EXIT_BUDGET_MS`](crate::physics::EXIT_BUDGET_MS)); a way in and a mascot
    /// borrow the value.
    const LONGEST_MS: u64 = pixtuoid_core::state::reducer::EXIT_GRACE_WINDOW.as_millis() as u64;

    /// For a walk of `walk_ms` in from the elevator, from `started_at`: its
    /// first part.
    pub(crate) fn way_in(started_at: SystemTime, walk_ms: u64) -> Self {
        DoorWindow {
            opens_at: started_at,
            open_ms: walk_ms.min(Self::LONGEST_MS),
        }
    }

    /// For a walk of `walk_ms` out to the elevator, from `started_at`: its last
    /// part, and the door shutting behind it.
    pub(crate) fn way_out(started_at: SystemTime, walk_ms: u64) -> Self {
        let shut_ms = walk_ms.saturating_sub(Self::LONGEST_MS);
        DoorWindow {
            opens_at: started_at + Duration::from_millis(shut_ms),
            // nothing swings behind a walk that takes no time
            open_ms: walk_ms - shut_ms + walk_ms.min(TRANSITION_MS),
        }
    }

    /// Whether the door has shut again by `now`.
    pub(crate) fn over(self, now: SystemTime) -> bool {
        now >= self.opens_at + Duration::from_millis(self.open_ms)
    }

    fn frame_at(self, now: SystemTime) -> usize {
        let Ok(elapsed) = now.duration_since(self.opens_at) else {
            return 0;
        };
        let elapsed_ms = elapsed.as_millis() as u64;
        let remaining_ms = self.open_ms.saturating_sub(elapsed_ms);
        let half_ms = TRANSITION_MS / 2;
        if remaining_ms == 0 {
            0
        } else if elapsed_ms < half_ms {
            1
        } else if elapsed_ms < TRANSITION_MS || remaining_ms >= TRANSITION_MS {
            2
        } else {
            usize::from(remaining_ms >= half_ms)
        }
    }
}

/// The door's frame at `now` (0 shut, 1 half open, 2 open), as open as the walk
/// that needs it most.
pub(crate) fn door_frame(windows: impl IntoIterator<Item = DoorWindow>, now: SystemTime) -> usize {
    windows
        .into_iter()
        .map(|window| window.frame_at(now))
        .max()
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LONG_MS: u64 = 3 * DoorWindow::LONGEST_MS;

    fn at(ms: u64) -> SystemTime {
        SystemTime::UNIX_EPOCH + Duration::from_millis(1_700_000_000_000 + ms)
    }

    fn frame(window: DoorWindow, ms: u64) -> usize {
        door_frame([window], at(ms))
    }

    #[test]
    fn the_door_opens_and_shuts_over_a_walk_in() {
        let walk = DoorWindow::way_in(at(0), 2_000);
        let shown = [50, 150, 1_000, 1_850, 1_950, 2_000].map(|ms| frame(walk, ms));
        assert_eq!(shown, [1, 2, 2, 1, 0, 0]);
        assert_eq!(door_frame([], at(0)), 0, "shut with nobody walking");
    }

    #[test]
    fn the_door_shuts_behind_a_walk_out() {
        let walk = DoorWindow::way_out(at(0), 2_000);
        let shown = [50, 1_999, 2_050, 2_150, 2_200].map(|ms| (frame(walk, ms), walk.over(at(ms))));
        let swing = [(1, false), (2, false), (1, false), (0, false), (0, true)];
        assert_eq!(shown, swing);
        let still = DoorWindow::way_out(at(0), 0);
        assert_eq!((frame(still, 0), still.over(at(0))), (0, true));
    }

    #[test]
    fn a_long_walk_holds_the_door_only_while_near_it() {
        let (way_in, way_out) = (
            DoorWindow::way_in(at(0), LONG_MS),
            DoorWindow::way_out(at(0), LONG_MS),
        );
        let near = DoorWindow::LONGEST_MS / 2;
        assert_eq!([near, LONG_MS - near].map(|ms| frame(way_in, ms)), [2, 0]);
        assert_eq!([near, LONG_MS - near].map(|ms| frame(way_out, ms)), [0, 2]);
    }

    #[test]
    fn the_door_is_as_open_as_the_walk_that_needs_it_most() {
        let (opening, open) = (
            DoorWindow::way_in(at(950), 2_000),
            DoorWindow::way_in(at(0), 2_000),
        );
        assert_eq!(door_frame([opening, open], at(1_000)), 2);
        assert_eq!(door_frame([open, opening], at(1_000)), 2);
    }
}
