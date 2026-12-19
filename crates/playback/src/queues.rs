//! Several named queues, each with its own tracks, position and modes.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use crate::{queue::Queue, state::Repeat};

/// Name of the queue that exists from the start.
pub const DEFAULT_QUEUE_NAME: &str = "current";

/// Identifies a named queue for as long as the player runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, PartialOrd, Ord)]
pub struct QueueId(pub u32);

/// A queue with a name and the playback state it was left in.
#[derive(Debug, Clone)]
pub struct NamedQueue {
    id: QueueId,
    name: String,
    pub(crate) queue: Queue,
    pub(crate) repeat: Repeat,
    pub(crate) speed: f64,
    /// Where the current track was left, used when switching back.
    pub(crate) position_in_track: Duration,
    /// When it was first created, seconds since the epoch, kept when saving.
    pub(crate) created_at: i64,
}

impl NamedQueue {
    pub(crate) fn new(id: QueueId, name: String, queue: Queue, speed: f64) -> Self {
        Self {
            id,
            name,
            queue,
            repeat: Repeat::Off,
            speed,
            position_in_track: Duration::ZERO,
            created_at: 0,
        }
    }

    /// Its identifier.
    #[must_use]
    pub fn id(&self) -> QueueId {
        self.id
    }

    /// Its name, unique among the queues.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Its tracks and position.
    #[must_use]
    pub fn queue(&self) -> &Queue {
        &self.queue
    }

    /// Its repeat mode.
    #[must_use]
    pub fn repeat(&self) -> Repeat {
        self.repeat
    }

    /// Its playback speed, 1.0 being normal.
    #[must_use]
    pub fn speed(&self) -> f64 {
        self.speed
    }

    /// Where its current track was left.
    #[must_use]
    pub fn position_in_track(&self) -> Duration {
        self.position_in_track
    }
}

/// The named queues and which one plays.
#[derive(Debug, Clone)]
pub struct Queues {
    slots: Vec<NamedQueue>,
    active: usize,
    next_id: u32,
}

impl Queues {
    /// A single empty queue named [`DEFAULT_QUEUE_NAME`].
    pub(crate) fn new(queue: Queue, speed: f64) -> Self {
        Self {
            slots: vec![NamedQueue::new(
                QueueId(1),
                DEFAULT_QUEUE_NAME.to_owned(),
                queue,
                speed,
            )],
            active: 0,
            next_id: 2,
        }
    }

    /// The queue that plays.
    #[must_use]
    pub fn active(&self) -> &NamedQueue {
        &self.slots[self.active]
    }

    pub(crate) fn active_mut(&mut self) -> &mut NamedQueue {
        &mut self.slots[self.active]
    }

    /// The queue `id`, if it exists.
    #[must_use]
    pub fn get(&self, id: QueueId) -> Option<&NamedQueue> {
        self.slots.iter().find(|slot| slot.id == id)
    }

    /// Every queue, in creation order.
    pub fn iter(&self) -> impl Iterator<Item = &NamedQueue> {
        self.slots.iter()
    }

    /// How many queues there are.
    #[must_use]
    pub fn len(&self) -> usize {
        self.slots.len()
    }

    /// Always false: there is at least one queue.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.slots.is_empty()
    }

    /// Adds a queue named `name` (made unique) and returns its id.
    pub(crate) fn create(&mut self, name: &str, queue: Queue, speed: f64) -> QueueId {
        let id = QueueId(self.next_id);
        self.next_id += 1;
        let name = self.unique_name(name, None);
        self.slots.push(NamedQueue::new(id, name, queue, speed));
        id
    }

    /// Makes `id` the queue that plays; false when it does not exist.
    pub(crate) fn switch(&mut self, id: QueueId) -> bool {
        match self.slots.iter().position(|slot| slot.id == id) {
            Some(index) => {
                self.active = index;
                true
            }
            None => false,
        }
    }

    /// Renames `id` to `name`, made unique, and returns the old and new names.
    pub(crate) fn rename(&mut self, id: QueueId, name: &str) -> Option<(String, String)> {
        let index = self.slots.iter().position(|slot| slot.id == id)?;
        let name = self.unique_name(name, Some(id));
        let old = std::mem::replace(&mut self.slots[index].name, name.clone());
        Some((old, name))
    }

    /// Removes `id`, unless it is the last queue, and returns it.
    ///
    /// Removing the playing queue makes its neighbor play.
    pub(crate) fn remove(&mut self, id: QueueId) -> Option<NamedQueue> {
        if self.slots.len() < 2 {
            return None;
        }
        let index = self.slots.iter().position(|slot| slot.id == id)?;
        let removed = self.slots.remove(index);
        if index < self.active || self.active >= self.slots.len() {
            self.active = self.active.saturating_sub(1);
        }
        Some(removed)
    }

    /// Replaces every queue with `restored`, the first playing; ids are reassigned.
    pub(crate) fn restore(&mut self, restored: Vec<NamedQueue>) {
        if restored.is_empty() {
            return;
        }
        self.slots.clear();
        self.active = 0;
        for mut slot in restored {
            slot.id = QueueId(self.next_id);
            self.next_id += 1;
            slot.name = self.unique_name(&slot.name, None);
            self.slots.push(slot);
        }
    }

    /// `name`, trimmed and with a number added when another queue has it.
    fn unique_name(&self, name: &str, except: Option<QueueId>) -> String {
        let base = match name.trim() {
            "" => "Queue",
            trimmed => trimmed,
        };
        let taken = |candidate: &str| {
            self.slots
                .iter()
                .any(|slot| Some(slot.id) != except && slot.name == candidate)
        };
        if !taken(base) {
            return base.to_owned();
        }
        (2..)
            .map(|number| format!("{base} {number}"))
            .find(|candidate| !taken(candidate))
            .unwrap_or_else(|| base.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use overture_library::TrackId;

    use super::*;

    #[test]
    fn create_switch_rename_delete() {
        let mut queues = Queues::new(Queue::with_seed(1), 1.0);
        let first = queues.active().id();
        let mut other = Queue::with_seed(2);
        other.append(&[TrackId(5)]);
        let second = queues.create("Party", other, 1.25);
        assert_eq!(queues.len(), 2);
        assert_eq!(queues.active().id(), first);
        assert!(queues.switch(second));
        assert_eq!(queues.active().name(), "Party");
        assert_eq!(queues.active().queue().current(), Some(TrackId(5)));
        assert!((queues.active().speed() - 1.25).abs() < f64::EPSILON);
        assert!(!queues.switch(QueueId(99)));

        let third = queues.create("Party", Queue::with_seed(3), 1.0);
        assert_eq!(queues.get(third).map(NamedQueue::name), Some("Party 2"));
        assert_eq!(
            queues.rename(third, " Work "),
            Some(("Party 2".to_owned(), "Work".to_owned()))
        );
        assert_eq!(
            queues.rename(third, DEFAULT_QUEUE_NAME).map(|(_, new)| new),
            Some(format!("{DEFAULT_QUEUE_NAME} 2"))
        );

        assert!(queues.remove(second).is_some());
        assert_eq!(queues.len(), 2);
        assert!(queues.get(queues.active().id()).is_some());
        assert!(queues.remove(first).is_some());
        assert!(queues.remove(third).is_none(), "the last queue stays");
        assert_eq!(queues.active().id(), third);
    }
}
