//! Which rows of a track list are selected, for bulk actions.
//!
//! A plain click selects one row, Ctrl (Cmd on macOS) toggles a row, Shift
//! extends from the last plainly clicked row, and Ctrl+A selects them all.

// Rust guideline compliant 2026-10-09

use std::{collections::BTreeSet, sync::Arc};

use gpui::{App, AppContext as _, Entity, FocusHandle, KeyDownEvent, Modifiers, Window};

/// How a click changes the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    /// Selects only the clicked row.
    Only,
    /// Adds or removes the clicked row.
    Toggle,
    /// Selects every row from the anchor to the clicked one.
    Extend,
}

impl Pick {
    /// The pick the held keys of a click ask for.
    #[must_use]
    pub fn from_modifiers(modifiers: Modifiers, cx: &App) -> Self {
        Self::from_keys(modifiers.shift, modifiers.secondary(cx))
    }

    /// The pick for Shift and the platform's secondary key (Ctrl or Cmd).
    #[must_use]
    pub const fn from_keys(shift: bool, secondary: bool) -> Self {
        if shift {
            Self::Extend
        } else if secondary {
            Self::Toggle
        } else {
            Self::Only
        }
    }
}

/// Selected row positions of one list.
#[derive(Debug, Clone, Default)]
pub struct Selection {
    rows: BTreeSet<usize>,
    anchor: Option<usize>,
    /// The rows the positions refer to; a different list clears the selection.
    list: Option<Arc<[usize]>>,
}

impl Selection {
    /// Applies a click on row `row`.
    pub fn click(&mut self, row: usize, pick: Pick) {
        match (pick, self.anchor) {
            (Pick::Extend, Some(anchor)) => {
                self.rows = (anchor.min(row)..=anchor.max(row)).collect();
            }
            (Pick::Toggle, _) => {
                if !self.rows.remove(&row) {
                    self.rows.insert(row);
                }
                self.anchor = Some(row);
            }
            (Pick::Only | Pick::Extend, _) => {
                self.rows = BTreeSet::from([row]);
                self.anchor = Some(row);
            }
        }
    }

    /// Selects nothing and makes `row` the start of the next Shift range.
    pub fn anchor_at(&mut self, row: usize) {
        self.rows.clear();
        self.anchor = Some(row);
    }

    /// Selects rows `0..len`.
    pub fn select_all(&mut self, len: usize) {
        self.rows = (0..len).collect();
        self.anchor = (len > 0).then_some(0);
    }

    /// Selects nothing.
    pub fn clear(&mut self) {
        self.rows.clear();
        self.anchor = None;
    }

    /// Clears the selection when `list` holds other rows than the last one seen.
    pub fn follow(&mut self, list: &Arc<[usize]>) {
        let same = self
            .list
            .as_ref()
            .is_some_and(|seen| Arc::ptr_eq(seen, list) || **seen == **list);
        if !same {
            self.clear();
            self.list = Some(Arc::clone(list));
        }
    }

    /// Whether row `row` is selected.
    #[must_use]
    pub fn contains(&self, row: usize) -> bool {
        self.rows.contains(&row)
    }

    /// How many rows are selected.
    #[must_use]
    pub fn len(&self) -> usize {
        self.rows.len()
    }

    /// Whether no row is selected.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    /// The selected rows in ascending order.
    #[must_use]
    pub fn rows(&self) -> Vec<usize> {
        self.rows.iter().copied().collect()
    }
}

/// A selection shared by a list's rows, with the focus that takes Ctrl+A.
#[derive(Debug)]
pub struct TableSelection {
    /// The selected rows.
    pub selection: Selection,
    /// Focused when a row is clicked, so the list receives key presses.
    pub focus: FocusHandle,
}

impl TableSelection {
    /// A new, empty selection entity.
    pub fn entity(cx: &mut App) -> Entity<Self> {
        cx.new(|cx| Self {
            selection: Selection::default(),
            focus: cx.focus_handle(),
        })
    }
}

/// Handles Ctrl+A (Cmd+A on macOS) and Escape for a list of `len` rows.
///
/// Attach it with `on_key_down` to the element tracking the selection's focus.
pub fn on_keys(
    selection: &Entity<TableSelection>,
    len: usize,
) -> impl Fn(&KeyDownEvent, &mut Window, &mut App) + 'static {
    let selection = selection.clone();
    move |event, _, cx| {
        let keystroke = &event.keystroke;
        let all = keystroke.key == "a" && keystroke.modifiers.secondary(cx);
        let escape = keystroke.key == "escape";
        if !all && !escape {
            return;
        }
        cx.stop_propagation();
        selection.update(cx, |table, cx| {
            if all {
                table.selection.select_all(len);
            } else {
                table.selection.clear();
            }
            cx.notify();
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plain_clicks_select_one_row() {
        let mut selection = Selection::default();
        selection.click(3, Pick::Only);
        selection.click(5, Pick::Only);
        assert_eq!(selection.rows(), vec![5]);
    }

    #[test]
    fn toggling_adds_and_removes_rows() {
        let mut selection = Selection::default();
        selection.click(1, Pick::Only);
        selection.click(4, Pick::Toggle);
        assert_eq!(selection.rows(), vec![1, 4]);
        selection.click(1, Pick::Toggle);
        assert_eq!(selection.rows(), vec![4]);
    }

    #[test]
    fn extending_selects_a_range_from_the_anchor_either_way() {
        let mut selection = Selection::default();
        selection.click(5, Pick::Only);
        selection.click(2, Pick::Extend);
        assert_eq!(selection.rows(), vec![2, 3, 4, 5]);
        selection.click(7, Pick::Extend);
        assert_eq!(selection.rows(), vec![5, 6, 7]);
    }

    #[test]
    fn extending_without_an_anchor_selects_one_row() {
        let mut selection = Selection::default();
        selection.click(2, Pick::Extend);
        assert_eq!(selection.rows(), vec![2]);
    }

    #[test]
    fn anchoring_clears_rows_and_starts_the_next_range() {
        let mut selection = Selection::default();
        selection.click(1, Pick::Only);
        selection.anchor_at(4);
        assert!(selection.is_empty());
        selection.click(6, Pick::Extend);
        assert_eq!(selection.rows(), vec![4, 5, 6]);
    }

    #[test]
    fn select_all_and_clear() {
        let mut selection = Selection::default();
        selection.select_all(4);
        assert_eq!(selection.len(), 4);
        selection.clear();
        assert!(selection.is_empty());
    }

    #[test]
    fn a_different_list_clears_the_selection() {
        let mut selection = Selection::default();
        let list: Arc<[usize]> = Arc::from([1, 2, 3]);
        selection.follow(&list);
        selection.click(1, Pick::Only);
        selection.follow(&Arc::from([1, 2, 3]));
        assert!(selection.contains(1));
        selection.follow(&Arc::from([3, 2, 1]));
        assert!(selection.is_empty());
    }

    #[test]
    fn modifiers_choose_the_pick() {
        assert_eq!(Pick::from_keys(true, false), Pick::Extend);
        assert_eq!(Pick::from_keys(true, true), Pick::Extend);
        assert_eq!(Pick::from_keys(false, true), Pick::Toggle);
        assert_eq!(Pick::from_keys(false, false), Pick::Only);
    }
}
