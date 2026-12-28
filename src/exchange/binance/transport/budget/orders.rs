//! An account's new orders in each of a product's windows: as many as
//! Binance's answers report, and beside them the ones of this process that no
//! answer has counted. Other answers may come first and not count one that is
//! on its way, so it is never taken for one of those they report.

use super::super::clock::Now;
use super::super::request::OrderWindow;
use super::window::Window;

#[derive(Debug)]
pub(super) struct Orders {
    /// The end of a -1015's pause of them, by the steady clock.
    pub(super) held_until_ms: Option<i64>,
    /// The end of its pause of entries, which is later where nothing says
    /// which window is spent.
    pub(super) entries_held_until_ms: Option<i64>,
    /// How many this process sent whose answers have not come.
    on_their_way: u32,
    windows: Vec<Placed>,
}

/// The ones placed in one of the windows.
#[derive(Debug)]
struct Placed {
    /// As many as an answer reported.
    reported: Window,
    /// The ones of this process whose own answers reported none, or never
    /// came: Binance may have taken them all the same.
    unreported: Window,
}

impl Orders {
    /// None yet, in any of `windows`.
    pub(super) fn new(windows: &[OrderWindow]) -> Self {
        let none = |window: &OrderWindow| Placed {
            reported: Window::new(window.length_ms),
            unreported: Window::new(window.length_ms),
        };
        Self {
            held_until_ms: None,
            entries_held_until_ms: None,
            on_their_way: 0,
            windows: windows.iter().map(none).collect(),
        }
    }

    /// Records what an answer that arrived at steady time `answered_ms`
    /// states of each window.
    pub(super) fn record(&mut self, now: Now, answered_ms: i64, stated: &[Option<u32>]) {
        for (window, stated) in self.windows.iter_mut().zip(stated) {
            if let Some(count) = stated {
                window.reported.record(now, answered_ms, *count);
            }
        }
    }

    /// Counts one more, on its way from now on.
    pub(super) fn depart(&mut self) {
        self.on_their_way = self.on_their_way.saturating_add(1);
    }

    /// Takes one off its way at `now`, as its answer came and states
    /// `stated`, or as nobody waits for it. Where nothing is stated of a
    /// window, it goes on counting in that one until it ends.
    pub(super) fn land(&mut self, now: Now, stated: &[Option<u32>]) {
        self.on_their_way = self.on_their_way.saturating_sub(1);
        for (index, window) in self.windows.iter_mut().enumerate() {
            if stated.get(index).copied().flatten().is_none() {
                window.unreported.add(now);
            }
        }
    }

    /// How many an answer reported in the current one of the windows at
    /// `index`.
    pub(super) fn reported(&self, now: Now, index: usize) -> u32 {
        self.windows
            .get(index)
            .map_or(0, |window| window.reported.count(now))
    }

    /// How many there may be in it: as many as reported, and the ones that
    /// no answer has counted.
    pub(super) fn placed(&self, now: Now, index: usize) -> u32 {
        let unreported = self
            .windows
            .get(index)
            .map_or(0, |window| window.unreported.count(now));
        self.reported(now, index)
            .saturating_add(unreported)
            .saturating_add(self.on_their_way)
    }
}
