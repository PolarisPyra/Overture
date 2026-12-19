//! The list of tracks to play and the position in it.

// Rust guideline compliant 2026-10-09

use std::ops::Range;

use overture_library::{SavedQueue, TrackId};

use crate::state::Repeat;

/// How the queue is shuffled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShuffleMode {
    /// Tracks play in the order they were added.
    #[default]
    Off,
    /// Tracks play in random order.
    Tracks,
    /// Albums play in random order, each album's tracks in order.
    Albums,
}

/// Tracks in play order, with the current one marked.
///
/// Shuffle reorders the tracks after the current one and remembers each
/// entry's place in the original order, so turning it off restores it even
/// after tracks were added or removed meanwhile.
#[derive(Debug, Clone)]
pub struct Queue {
    tracks: Vec<TrackId>,
    /// While shuffled, each entry's position in the unshuffled order.
    original: Option<Vec<usize>>,
    mode: ShuffleMode,
    current: usize,
    /// Xorshift state of the shuffle; never zero.
    rng: u64,
}

impl Default for Queue {
    fn default() -> Self {
        Self::with_seed(time_seed())
    }
}

impl Queue {
    /// An empty queue whose shuffles derive from `seed`, for reproducible orders.
    #[must_use]
    pub fn with_seed(seed: u64) -> Self {
        Self {
            tracks: Vec::new(),
            original: None,
            mode: ShuffleMode::Off,
            current: 0,
            rng: seed | 1,
        }
    }

    /// Replaces the queue with `tracks`, positioned on `start`.
    pub fn set(&mut self, tracks: Vec<TrackId>, start: usize, shuffle: bool) {
        let mode = if shuffle {
            ShuffleMode::Tracks
        } else {
            ShuffleMode::Off
        };
        self.replace(tracks, start, mode, &|_| None);
    }

    /// Replaces the queue with `tracks`, positioned on `start`, shuffled by `mode`.
    ///
    /// `album` names each track's album, for [`ShuffleMode::Albums`].
    pub fn replace(
        &mut self,
        tracks: Vec<TrackId>,
        start: usize,
        mode: ShuffleMode,
        album: &dyn Fn(TrackId) -> Option<usize>,
    ) {
        self.current = start.min(tracks.len().saturating_sub(1));
        self.tracks = tracks;
        self.original = None;
        self.mode = ShuffleMode::Off;
        self.set_shuffle_mode(mode, album);
    }

    /// The tracks in play order.
    #[must_use]
    pub fn tracks(&self) -> &[TrackId] {
        &self.tracks
    }

    /// How many entries the queue holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.tracks.len()
    }

    /// Whether the queue holds nothing.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.tracks.is_empty()
    }

    /// Position of the current track.
    #[must_use]
    pub fn position(&self) -> usize {
        self.current
    }

    /// The current track.
    #[must_use]
    pub fn current(&self) -> Option<TrackId> {
        self.tracks.get(self.current).copied()
    }

    /// The tracks after the current one.
    #[must_use]
    pub fn upcoming(&self) -> &[TrackId] {
        self.tracks.get(self.current + 1..).unwrap_or_default()
    }

    /// How the queue is shuffled.
    #[must_use]
    pub fn shuffle_mode(&self) -> ShuffleMode {
        self.mode
    }

    /// The position after the current one under `repeat`, without moving.
    #[must_use]
    pub fn next_position(&self, repeat: Repeat) -> Option<usize> {
        if self.tracks.is_empty() {
            return None;
        }
        match repeat {
            Repeat::One => Some(self.current),
            Repeat::All if self.current + 1 >= self.tracks.len() => Some(0),
            _ => (self.current + 1 < self.tracks.len()).then_some(self.current + 1),
        }
    }

    /// The track after the current one under `repeat`, without moving.
    #[must_use]
    pub fn peek_next(&self, repeat: Repeat) -> Option<TrackId> {
        self.next_position(repeat).map(|index| self.tracks[index])
    }

    /// Moves to the next track under `repeat` and returns it.
    pub fn advance(&mut self, repeat: Repeat) -> Option<TrackId> {
        let next = self.next_position(repeat)?;
        self.current = next;
        self.current()
    }

    /// Moves to the previous track, staying on the first.
    pub fn back(&mut self) -> Option<TrackId> {
        self.current = self.current.saturating_sub(1);
        self.current()
    }

    /// Moves to position `index`.
    pub fn jump(&mut self, index: usize) -> Option<TrackId> {
        if index < self.tracks.len() {
            self.current = index;
        }
        self.current()
    }

    /// Inserts `tracks` right after the current one.
    ///
    /// While shuffled they also follow the current track in the original
    /// order, so they still play next once shuffle is turned off.
    pub fn play_next(&mut self, tracks: &[TrackId]) {
        let at = if self.tracks.is_empty() {
            0
        } else {
            self.current + 1
        };
        let origin = match &self.original {
            Some(original) => original.get(self.current).map_or(0, |origin| origin + 1),
            None => at,
        };
        self.insert_entries(at, tracks, origin);
    }

    /// Appends `tracks` to the end.
    pub fn append(&mut self, tracks: &[TrackId]) {
        let at = self.tracks.len();
        self.insert_entries(at, tracks, at);
    }

    /// Inserts `tracks` before position `index`, or at the end past it.
    ///
    /// Inserting at or before the current position keeps the current track
    /// current.
    pub fn insert_at(&mut self, index: usize, tracks: &[TrackId]) {
        let at = index.min(self.tracks.len());
        let origin = match &self.original {
            Some(original) => original.get(at).copied().unwrap_or(self.tracks.len()),
            None => at,
        };
        let was_empty = self.tracks.is_empty();
        self.insert_entries(at, tracks, origin);
        if !was_empty && at <= self.current {
            self.current += tracks.len();
        }
    }

    /// Removes the entry at `index`; the current track cannot be removed.
    pub fn remove(&mut self, index: usize) {
        self.remove_many(&[index]);
    }

    /// Removes the entries at `indices`, except the current one.
    pub fn remove_many(&mut self, indices: &[usize]) {
        let mut indices: Vec<usize> = indices
            .iter()
            .copied()
            .filter(|index| *index < self.tracks.len() && *index != self.current)
            .collect();
        indices.sort_unstable();
        indices.dedup();
        for index in indices.into_iter().rev() {
            self.tracks.remove(index);
            if let Some(original) = &mut self.original {
                original.remove(index);
            }
            if index < self.current {
                self.current -= 1;
            }
        }
        self.compact();
    }

    /// Empties the queue.
    pub fn clear(&mut self) {
        self.tracks.clear();
        self.original = self.original.as_ref().map(|_| Vec::new());
        self.current = 0;
    }

    /// Removes every entry after the current one.
    pub fn clear_upcoming(&mut self) {
        let keep = (self.current + 1).min(self.tracks.len());
        self.tracks.truncate(keep);
        if let Some(original) = &mut self.original {
            original.truncate(keep);
        }
        self.compact();
    }

    /// Moves the entry at `from` so it ends up at `to`.
    pub fn move_entry(&mut self, from: usize, to: usize) {
        self.move_range(from..from + 1, to);
    }

    /// Moves the entries in `range` so the first ends up at `to`.
    ///
    /// `to` is clamped so the whole range fits; the current track stays
    /// current wherever it moves.
    pub fn move_range(&mut self, range: Range<usize>, to: usize) {
        let end = range.end.min(self.tracks.len());
        if range.start >= end {
            return;
        }
        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        let moved: Vec<usize> = order.drain(range.start..end).collect();
        let at = to.min(order.len());
        order.splice(at..at, moved);
        self.tracks = order.iter().map(|index| self.tracks[*index]).collect();
        if let Some(original) = &mut self.original {
            *original = order.iter().map(|index| original[*index]).collect();
        }
        self.current = order
            .iter()
            .position(|index| *index == self.current)
            .unwrap_or(0);
    }

    /// Shuffles or restores the order of the tracks after the current one.
    pub fn set_shuffle(&mut self, shuffle: bool) {
        let mode = if shuffle {
            ShuffleMode::Tracks
        } else {
            ShuffleMode::Off
        };
        if shuffle != (self.mode != ShuffleMode::Off) {
            self.set_shuffle_mode(mode, &|_| None);
        }
    }

    /// Shuffles the tracks after the current one by `mode`, or restores their order.
    ///
    /// `album` names each track's album, for [`ShuffleMode::Albums`];
    /// tracks without one are shuffled on their own.
    pub fn set_shuffle_mode(
        &mut self,
        mode: ShuffleMode,
        album: &dyn Fn(TrackId) -> Option<usize>,
    ) {
        self.unshuffle();
        self.mode = mode;
        match mode {
            ShuffleMode::Off => {}
            ShuffleMode::Tracks => self.shuffle_tracks(),
            ShuffleMode::Albums => self.shuffle_albums(album),
        }
    }

    /// The queue as stored in the library database under `name`.
    ///
    /// Only the order, position and shuffle flag are filled in; the caller
    /// adds the playback state.
    #[must_use]
    pub fn to_saved(&self, name: &str) -> SavedQueue {
        SavedQueue {
            name: name.to_owned(),
            tracks: self.tracks.clone(),
            original_positions: self
                .original
                .clone()
                .unwrap_or_else(|| (0..self.tracks.len()).collect()),
            position: self.current,
            shuffle: self.mode != ShuffleMode::Off,
            ..SavedQueue::default()
        }
    }

    /// Rebuilds a queue saved with [`Queue::to_saved`], dropping tracks `exists` rejects.
    ///
    /// A shuffled queue comes back in [`ShuffleMode::Tracks`], the only mode
    /// the database records.
    #[must_use]
    pub fn from_saved(saved: &SavedQueue, exists: impl Fn(TrackId) -> bool, seed: u64) -> Self {
        let mut queue = Self::with_seed(seed);
        let valid = is_permutation(&saved.original_positions, saved.tracks.len());
        let mut original = Vec::new();
        let mut current = None;
        for (index, track) in saved.tracks.iter().enumerate() {
            if !exists(*track) {
                continue;
            }
            if index >= saved.position && current.is_none() {
                current = Some(queue.tracks.len());
            }
            queue.tracks.push(*track);
            original.push(if valid {
                saved.original_positions[index]
            } else {
                index
            });
        }
        queue.current = current.unwrap_or(queue.tracks.len().saturating_sub(1));
        if saved.shuffle {
            queue.mode = ShuffleMode::Tracks;
            queue.original = Some(original);
            queue.compact();
        }
        queue
    }

    /// Inserts `tracks` at play position `at` and original position `origin`.
    fn insert_entries(&mut self, at: usize, tracks: &[TrackId], origin: usize) {
        self.tracks.splice(at..at, tracks.iter().copied());
        if let Some(original) = &mut self.original {
            for value in original.iter_mut().filter(|value| **value >= origin) {
                *value += tracks.len();
            }
            original.splice(at..at, origin..origin + tracks.len());
        }
    }

    /// Renumbers the original positions to 0..len, keeping their order.
    fn compact(&mut self) {
        let Some(original) = &mut self.original else {
            return;
        };
        let mut ranked: Vec<usize> = (0..original.len()).collect();
        ranked.sort_by_key(|index| original[*index]);
        for (rank, index) in ranked.into_iter().enumerate() {
            original[index] = rank;
        }
    }

    /// Puts every entry back in its original order.
    fn unshuffle(&mut self) {
        self.mode = ShuffleMode::Off;
        let Some(original) = self.original.take() else {
            return;
        };
        let mut order: Vec<usize> = (0..self.tracks.len()).collect();
        order.sort_by_key(|index| original[*index]);
        self.tracks = order.iter().map(|index| self.tracks[*index]).collect();
        self.current = order
            .iter()
            .position(|index| *index == self.current)
            .unwrap_or(0);
    }

    fn shuffle_tracks(&mut self) {
        let mut entries = self.start_shuffle();
        for i in (1..entries.len()).rev() {
            let j = self.random_below(i + 1);
            entries.swap(i, j);
        }
        self.finish_shuffle(entries);
    }

    fn shuffle_albums(&mut self, album: &dyn Fn(TrackId) -> Option<usize>) {
        let entries = self.start_shuffle();
        let playing = self.current().and_then(album);
        // The rest of the playing album stays next, in order.
        let lead = entries
            .iter()
            .take_while(|(track, _)| playing.is_some() && album(*track) == playing)
            .count();
        let mut groups: Vec<(Option<usize>, Vec<(TrackId, usize)>)> = Vec::new();
        for entry in &entries[lead..] {
            let key = album(entry.0);
            match groups
                .iter_mut()
                .find(|(group, _)| key.is_some() && *group == key)
            {
                Some((_, members)) => members.push(*entry),
                None => groups.push((key, vec![*entry])),
            }
        }
        for i in (1..groups.len()).rev() {
            let j = self.random_below(i + 1);
            groups.swap(i, j);
        }
        let mut shuffled = entries[..lead].to_vec();
        shuffled.extend(groups.into_iter().flat_map(|(_, members)| members));
        self.finish_shuffle(shuffled);
    }

    /// The entries after the current one with their original positions.
    fn start_shuffle(&mut self) -> Vec<(TrackId, usize)> {
        let original: Vec<usize> = (0..self.tracks.len()).collect();
        let start = (self.current + 1).min(self.tracks.len());
        let entries = self.tracks[start..]
            .iter()
            .copied()
            .zip(original[start..].iter().copied())
            .collect();
        self.original = Some(original);
        entries
    }

    fn finish_shuffle(&mut self, entries: Vec<(TrackId, usize)>) {
        let start = (self.current + 1).min(self.tracks.len());
        self.tracks.truncate(start);
        let original = self.original.get_or_insert_with(Vec::new);
        original.truncate(start);
        for (track, origin) in entries {
            self.tracks.push(track);
            original.push(origin);
        }
    }

    /// A random index below `bound`.
    fn random_below(&mut self, bound: usize) -> usize {
        // Xorshift: no RNG crate for one shuffle per click.
        self.rng ^= self.rng << 13;
        self.rng ^= self.rng >> 7;
        self.rng ^= self.rng << 17;
        usize::try_from(self.rng % bound as u64).unwrap_or(0)
    }
}

/// Whether `values` holds each of 0..len exactly once.
fn is_permutation(values: &[usize], len: usize) -> bool {
    if values.len() != len {
        return false;
    }
    let mut seen = vec![false; len];
    values
        .iter()
        .all(|value| *value < len && !std::mem::replace(&mut seen[*value], true))
}

/// A seed that differs between queues.
pub(crate) fn time_seed() -> u64 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.subsec_nanos());
    u64::from(nanos) | 1
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids(range: Range<i64>) -> Vec<TrackId> {
        range.map(TrackId).collect()
    }

    fn raw(queue: &Queue) -> Vec<i64> {
        queue.tracks().iter().map(|id| id.0).collect()
    }

    fn queue(len: i64, start: usize) -> Queue {
        let mut queue = Queue::with_seed(7);
        queue.set(ids(0..len), start, false);
        queue
    }

    #[test]
    fn moves_keep_the_current_track() {
        let mut q = queue(5, 2);
        q.move_entry(0, 4);
        assert_eq!(raw(&q), [1, 2, 3, 4, 0]);
        assert_eq!(q.current(), Some(TrackId(2)));
        q.move_entry(1, 0);
        assert_eq!(raw(&q), [2, 1, 3, 4, 0]);
        assert_eq!(q.position(), 0);
        q.move_range(2..4, 0);
        assert_eq!(raw(&q), [3, 4, 2, 1, 0]);
        assert_eq!(q.current(), Some(TrackId(2)));
        q.move_range(0..2, 99);
        assert_eq!(raw(&q), [2, 1, 0, 3, 4]);
        q.move_range(7..9, 0);
        assert_eq!(raw(&q), [2, 1, 0, 3, 4]);
    }

    #[test]
    fn removal_spares_the_current_track() {
        let mut q = queue(6, 3);
        q.remove_many(&[0, 3, 5, 5, 42]);
        assert_eq!(raw(&q), [1, 2, 3, 4]);
        assert_eq!(q.current(), Some(TrackId(3)));
        q.remove(1);
        assert_eq!(raw(&q), [1, 3, 4]);
        assert_eq!(q.position(), 1);
    }

    #[test]
    fn clearing() {
        let mut q = queue(5, 1);
        q.clear_upcoming();
        assert_eq!(raw(&q), [0, 1]);
        assert_eq!(q.current(), Some(TrackId(1)));
        q.clear();
        assert!(q.is_empty());
        assert_eq!(q.current(), None);
        q.append(&ids(9..10));
        assert_eq!(q.current(), Some(TrackId(9)));
    }

    #[test]
    fn insertion_positions() {
        let mut q = queue(3, 1);
        q.insert_at(0, &ids(10..12));
        assert_eq!(raw(&q), [10, 11, 0, 1, 2]);
        assert_eq!(q.current(), Some(TrackId(1)));
        q.insert_at(99, &ids(20..21));
        assert_eq!(raw(&q), [10, 11, 0, 1, 2, 20]);
        q.play_next(&ids(30..31));
        assert_eq!(q.peek_next(Repeat::Off), Some(TrackId(30)));
    }

    #[test]
    fn shuffle_keeps_the_current_track_and_restores_the_order() {
        let mut q = queue(20, 4);
        q.set_shuffle(true);
        assert_eq!(q.position(), 4);
        assert_eq!(q.current(), Some(TrackId(4)));
        assert_eq!(&raw(&q)[..5], [0, 1, 2, 3, 4]);
        assert_ne!(raw(&q), (0..20).collect::<Vec<_>>());
        let mut rest = raw(&q)[5..].to_vec();
        rest.sort_unstable();
        assert_eq!(rest, (5..20).collect::<Vec<_>>());
        q.advance(Repeat::Off);
        let now = q.current();
        q.set_shuffle(false);
        assert_eq!(raw(&q), (0..20).collect::<Vec<_>>());
        assert_eq!(q.current(), now);
    }

    #[test]
    fn same_seed_same_shuffle() {
        let mut a = queue(30, 0);
        let mut b = queue(30, 0);
        a.set_shuffle(true);
        b.set_shuffle(true);
        assert_eq!(raw(&a), raw(&b));
    }

    #[test]
    fn play_next_and_append_survive_unshuffling() {
        let mut q = queue(10, 2);
        q.set_shuffle(true);
        q.play_next(&ids(100..102));
        q.append(&ids(200..201));
        assert_eq!(q.peek_next(Repeat::Off), Some(TrackId(100)));
        q.remove(q.tracks().iter().position(|id| id.0 == 5).unwrap_or(0));
        q.set_shuffle(false);
        assert_eq!(raw(&q), [0, 1, 2, 100, 101, 3, 4, 6, 7, 8, 9, 200]);
        assert_eq!(q.current(), Some(TrackId(2)));
    }

    #[test]
    fn album_shuffle_keeps_albums_together() {
        // Albums of four tracks: ids 0-3, 4-7, 8-11, 12-15.
        let album = |id: TrackId| usize::try_from(id.0 / 4).ok();
        let mut q = Queue::with_seed(11);
        q.replace(ids(0..16), 1, ShuffleMode::Albums, &album);
        let order = raw(&q);
        assert_eq!(
            &order[..4],
            [0, 1, 2, 3],
            "the playing album finishes first"
        );
        for chunk in order[4..].chunks(4) {
            let first = chunk[0];
            assert_eq!(first % 4, 0);
            assert_eq!(chunk, [first, first + 1, first + 2, first + 3]);
        }
        q.set_shuffle_mode(ShuffleMode::Off, &album);
        assert_eq!(raw(&q), (0..16).collect::<Vec<_>>());
    }

    #[test]
    fn repeat_and_ends() {
        let mut q = queue(3, 2);
        assert_eq!(q.peek_next(Repeat::Off), None);
        assert_eq!(q.peek_next(Repeat::All), Some(TrackId(0)));
        assert_eq!(q.peek_next(Repeat::One), Some(TrackId(2)));
        assert_eq!(q.advance(Repeat::All), Some(TrackId(0)));
        assert_eq!(q.back(), Some(TrackId(0)));
        assert_eq!(Queue::with_seed(1).peek_next(Repeat::All), None);
    }

    #[test]
    fn saved_queues_round_trip() {
        let mut q = queue(8, 3);
        q.set_shuffle(true);
        let saved = q.to_saved("current");
        assert!(saved.shuffle);
        let restored = Queue::from_saved(&saved, |_| true, 3);
        assert_eq!(restored.tracks(), q.tracks());
        assert_eq!(restored.position(), 3);
        let mut unshuffled = restored.clone();
        unshuffled.set_shuffle(false);
        assert_eq!(raw(&unshuffled), (0..8).collect::<Vec<_>>());
    }

    #[test]
    fn restoring_drops_missing_tracks() {
        let saved = SavedQueue {
            tracks: ids(0..5),
            original_positions: vec![0, 0, 0, 0, 0],
            position: 2,
            ..SavedQueue::default()
        };
        let restored = Queue::from_saved(&saved, |id| id.0 != 2 && id.0 != 0, 1);
        assert_eq!(raw(&restored), [1, 3, 4]);
        assert_eq!(restored.current(), Some(TrackId(3)));
        let gone = Queue::from_saved(&saved, |_| false, 1);
        assert!(gone.is_empty());
    }
}
