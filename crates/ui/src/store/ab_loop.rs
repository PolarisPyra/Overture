//! A-B repeat: play one stretch of the current track over and over.
//!
//! The engine seeks by reopening its decoder, so the loop is kept here: a
//! light watcher seeks back to A once playback passes B, and lets go when
//! the track changes.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use gpui::{AsyncApp, Context, WeakEntity};
use overture_library::TrackId;

use super::Store;

/// How often the watcher checks whether playback passed B.
const WATCH: Duration = Duration::from_millis(20);
/// Shortest loop; a B closer to A than this starts over from a new A.
const SHORTEST: Duration = Duration::from_millis(500);

/// The stretch of one track being repeated.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AbLoop {
    /// The track the points belong to.
    pub track: TrackId,
    /// Where each repeat starts.
    pub a: Duration,
    /// Where each repeat ends; `None` until the user marks it.
    pub b: Option<Duration>,
}

/// The loop after pressing the A-B button at `position` of `track`.
///
/// The first press marks A, the second B (or a new A when it is not at
/// least [`SHORTEST`] after A), the third clears the loop.
fn advance(current: Option<AbLoop>, track: TrackId, position: Duration) -> Option<AbLoop> {
    match current {
        Some(AbLoop {
            track: owner,
            a,
            b: None,
        }) if owner == track => {
            if position >= a + SHORTEST {
                Some(AbLoop {
                    track,
                    a,
                    b: Some(position),
                })
            } else {
                Some(AbLoop {
                    track,
                    a: position,
                    b: None,
                })
            }
        }
        Some(AbLoop {
            track: owner,
            b: Some(_),
            ..
        }) if owner == track => None,
        _ => Some(AbLoop {
            track,
            a: position,
            b: None,
        }),
    }
}

impl Store {
    /// The A-B loop of the current track, if one is marked.
    #[must_use]
    pub fn ab_loop(&self) -> Option<AbLoop> {
        self.shell.desktop.ab
    }

    /// Marks A, then B, then clears the loop, at the current position.
    pub fn cycle_ab_loop(&mut self, cx: &mut Context<Self>) {
        let live = self.live();
        let Some(track) = live.track else {
            return;
        };
        self.shell.desktop.ab = advance(self.shell.desktop.ab, track, live.position);
        self.watch_ab_loop(cx);
        cx.notify();
    }

    /// Stops repeating.
    pub fn clear_ab_loop(&mut self, cx: &mut Context<Self>) {
        self.shell.desktop.ab = None;
        self.shell.desktop.ab_task = None;
        cx.notify();
    }

    /// Starts the watcher while a whole loop is marked, and stops it otherwise.
    fn watch_ab_loop(&mut self, cx: &mut Context<Self>) {
        let complete = self.shell.desktop.ab.is_some_and(|ab| ab.b.is_some());
        if !complete {
            self.shell.desktop.ab_task = None;
            return;
        }
        if self.shell.desktop.ab_task.is_some() {
            return;
        }
        self.shell.desktop.ab_task = Some(cx.spawn(
            async move |this: WeakEntity<Self>, cx: &mut AsyncApp| loop {
                cx.background_executor().timer(WATCH).await;
                let keep = this.update(cx, |store, cx| store.check_ab_loop(cx));
                if !matches!(keep, Ok(true)) {
                    break;
                }
            },
        ));
    }

    /// Seeks back to A once playback passed B; returns whether to keep watching.
    fn check_ab_loop(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(AbLoop {
            track,
            a,
            b: Some(b),
        }) = self.shell.desktop.ab
        else {
            self.shell.desktop.ab_task = None;
            return false;
        };
        let live = self.live();
        if live.track != Some(track) {
            // Another track plays: the marks meant nothing there.
            self.shell.desktop.ab = None;
            self.shell.desktop.ab_task = None;
            cx.notify();
            return false;
        }
        if live.playing && live.position >= b {
            self.seek(a, cx);
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const T: TrackId = TrackId(1);

    fn secs(value: u64) -> Duration {
        Duration::from_secs(value)
    }

    #[test]
    fn presses_mark_a_then_b_then_clear() {
        let a = advance(None, T, secs(10));
        assert_eq!(
            a,
            Some(AbLoop {
                track: T,
                a: secs(10),
                b: None
            })
        );
        let ab = advance(a, T, secs(20));
        assert_eq!(
            ab,
            Some(AbLoop {
                track: T,
                a: secs(10),
                b: Some(secs(20))
            })
        );
        assert_eq!(advance(ab, T, secs(25)), None);
    }

    #[test]
    fn b_before_a_marks_a_new_a() {
        let a = advance(None, T, secs(10));
        assert_eq!(
            advance(a, T, secs(5)),
            Some(AbLoop {
                track: T,
                a: secs(5),
                b: None
            })
        );
    }

    #[test]
    fn another_track_starts_over() {
        let ab = Some(AbLoop {
            track: T,
            a: secs(1),
            b: Some(secs(4)),
        });
        assert_eq!(
            advance(ab, TrackId(2), secs(3)),
            Some(AbLoop {
                track: TrackId(2),
                a: secs(3),
                b: None
            })
        );
    }
}
