//! Queue editing and transport beyond what the player bar needs.
//!
//! Removals hand back what they removed, so the queue panel can offer Undo.

// Rust guideline compliant 2026-10-09

use std::time::{Duration, Instant};

use gpui::{AsyncApp, Context, WeakEntity};
use overture_library::TrackId;
use overture_playback::Repeat;

use super::Store;

impl Store {
    /// Removes every queue entry except the current track; returns what went, for undo.
    pub fn clear_queue(&mut self, cx: &mut Context<Self>) -> Vec<(usize, TrackId)> {
        let current = self.controller.queue().position();
        let others: Vec<usize> = (0..self.controller.queue().len())
            .filter(|&index| index != current)
            .collect();
        self.remove_many_from_queue(&others, cx)
    }

    /// Removes every entry after the current track; returns what went, for undo.
    pub fn clear_upcoming(&mut self, cx: &mut Context<Self>) -> Vec<(usize, TrackId)> {
        let queue = self.controller.queue();
        let removed = entries(
            queue.tracks(),
            (queue.position() + 1..queue.len()).collect(),
        );
        self.controller.clear_upcoming(&self.library);
        self.sync(cx);
        removed
    }

    /// Removes the queue entries at `indices`, never the current track.
    ///
    /// Returns each removed entry with the position it had, in order, so
    /// [`Store::restore_to_queue`] can put them back.
    pub fn remove_many_from_queue(
        &mut self,
        indices: &[usize],
        cx: &mut Context<Self>,
    ) -> Vec<(usize, TrackId)> {
        let queue = self.controller.queue();
        let current = queue.position();
        let mut indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|&index| index != current && index < queue.len())
            .collect();
        indices.sort_unstable();
        indices.dedup();
        let removed = entries(queue.tracks(), indices);
        let positions: Vec<usize> = removed.iter().map(|(index, _)| *index).collect();
        self.controller.remove_many(&self.library, &positions);
        self.sync(cx);
        removed
    }

    /// Puts entries removed by [`Store::remove_many_from_queue`] back where they were.
    pub fn restore_to_queue(&mut self, removed: &[(usize, TrackId)], cx: &mut Context<Self>) {
        // In ascending order each entry's old position is right again once
        // the ones before it are back.
        for &(index, id) in removed {
            self.controller.insert_at(&self.library, index, &[id]);
        }
        self.sync(cx);
    }

    /// Moves queue entry `from` so it ends up at position `to`.
    ///
    /// The current track stays current wherever it moves.
    pub fn move_in_queue(&mut self, from: usize, to: usize, cx: &mut Context<Self>) {
        let len = self.controller.queue().len();
        if from == to || from >= len {
            return;
        }
        self.controller
            .move_range(&self.library, from..from + 1, to.min(len - 1));
        self.sync(cx);
    }

    /// Saves the queue as a new playlist named `name`; returns its id.
    pub fn save_queue_as_playlist(&mut self, name: &str, cx: &mut Context<Self>) -> Option<i64> {
        let tracks = self.controller.queue().tracks().to_vec();
        self.create_playlist_with(name, "", &tracks, cx)
    }

    /// How long the queue plays from now: the rest of this track and every later one.
    #[must_use]
    pub fn queue_remaining(&self) -> Duration {
        let queue = self.controller.queue();
        let live = self.live();
        let current = live.duration.saturating_sub(live.position);
        let later: Duration = queue
            .tracks()
            .iter()
            .skip(queue.position() + 1)
            .filter_map(|&id| self.library.index_of(id))
            .map(|index| self.library.tracks[index].duration)
            .sum();
        if queue.current().is_some() {
            current + later
        } else {
            later
        }
    }

    /// Stops playback: pauses and rewinds the current track.
    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if self.player.playing {
            self.controller.toggle(&self.library);
        }
        self.controller.seek(&self.library, Duration::ZERO);
        self.shell.desktop.stopped = true;
        self.sync(cx);
        self.seeked();
    }

    /// Whether playback was stopped rather than paused.
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.shell.desktop.stopped
    }

    /// Turns shuffle on or off.
    pub fn set_shuffle(&mut self, shuffle: bool, cx: &mut Context<Self>) {
        if self.config.shuffle != shuffle {
            self.toggle_shuffle(cx);
        }
    }

    /// Sets the repeat mode.
    pub fn set_repeat(&mut self, repeat: Repeat, cx: &mut Context<Self>) {
        if self.config.repeat == repeat {
            return;
        }
        self.config.repeat = repeat;
        self.controller.set_repeat(&self.library, repeat);
        self.save_later(cx);
        self.sync(cx);
    }

    /// Mutes, or restores the volume from before muting.
    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        match self.shell.desktop.unmuted.take() {
            Some(volume) => self.set_volume(volume, cx),
            None => {
                let volume = self.config.volume;
                self.set_volume(0.0, cx);
                if volume > 0.0 {
                    self.shell.desktop.unmuted = Some(volume);
                }
            }
        }
    }

    /// Pauses playback after `delay`, or cancels the timer with `None`.
    ///
    /// The controller has no timer of its own, so the store keeps it.
    pub fn set_sleep_timer(&mut self, delay: Option<Duration>, cx: &mut Context<Self>) {
        self.shell.desktop.sleep = delay.map(|delay| {
            let task = cx.spawn(async move |this: WeakEntity<Self>, cx: &mut AsyncApp| {
                cx.background_executor().timer(delay).await;
                let _ = this.update(cx, |store, cx| {
                    store.shell.desktop.sleep = None;
                    if store.player.playing {
                        store.toggle(cx);
                    } else {
                        cx.notify();
                    }
                });
            });
            (Instant::now() + delay, task)
        });
        self.sync(cx);
    }

    /// Time left on the sleep timer, while one runs.
    #[must_use]
    pub fn sleep_remaining(&self) -> Option<Duration> {
        self.shell
            .desktop
            .sleep
            .as_ref()
            .map(|(deadline, _)| deadline.saturating_duration_since(Instant::now()))
    }

    /// Whether the volume is muted by [`Store::toggle_mute`].
    #[must_use]
    pub fn is_muted(&self) -> bool {
        self.shell.desktop.unmuted.is_some()
    }
}

/// The entries of `tracks` at ascending `indices`, with their positions.
fn entries(tracks: &[TrackId], indices: Vec<usize>) -> Vec<(usize, TrackId)> {
    indices
        .into_iter()
        .filter_map(|index| tracks.get(index).map(|&id| (index, id)))
        .collect()
}

#[cfg(test)]
mod tests {
    use overture_library::TrackId;
    use overture_playback::Queue;

    use super::entries;

    fn ids(values: &[i64]) -> Vec<TrackId> {
        values.iter().copied().map(TrackId).collect()
    }

    #[test]
    fn entries_keep_their_positions() {
        let tracks = ids(&[1, 2, 3, 4]);
        assert_eq!(
            entries(&tracks, vec![1, 3, 9]),
            vec![(1, TrackId(2)), (3, TrackId(4))]
        );
    }

    #[test]
    fn restoring_in_ascending_order_rebuilds_the_queue() {
        let mut queue = Queue::with_seed(1);
        queue.set(ids(&[1, 2, 3, 4, 5]), 2, false);
        let removed = entries(queue.tracks(), vec![0, 3, 4]);
        queue.remove_many(&[0, 3, 4]);
        assert_eq!(queue.tracks(), ids(&[2, 3]).as_slice());
        for &(index, id) in &removed {
            queue.insert_at(index, &[id]);
        }
        assert_eq!(queue.tracks(), ids(&[1, 2, 3, 4, 5]).as_slice());
        assert_eq!(queue.current(), Some(TrackId(3)));
    }
}
