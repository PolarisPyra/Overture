//! Five stars that show a rating from 0 to 10 in half stars and set it.
//!
//! Hovering previews the rating under the pointer; clicking sets it, and
//! clicking the current value again clears it. Dragging across the stars with
//! the button held sets each value passed.

// Rust guideline compliant 2026-10-09

use std::rc::Rc;

use gpui::{
    AnyElement, App, ElementId, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::{
    assets::{Icon, icon},
    theme::Palette,
};

/// Stars in a rating.
pub const STARS: u8 = 5;
/// The highest rating, five full stars.
pub const MAX: u8 = STARS * 2;

/// How much of one star a rating fills.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fill {
    /// Outline only.
    Empty,
    /// Left half.
    Half,
    /// Whole star.
    Full,
}

/// How much of star `star` (0 to 4) a rating of `value` (0 to 10) fills.
#[must_use]
pub const fn star_fill(value: u8, star: u8) -> Fill {
    let base = star * 2;
    if value >= base + 2 {
        Fill::Full
    } else if value == base + 1 {
        Fill::Half
    } else {
        Fill::Empty
    }
}

/// The rating a pointer over the left or right half of star `star` picks.
#[must_use]
pub const fn half_value(star: u8, right: bool) -> u8 {
    star * 2 + if right { 2 } else { 1 }
}

/// The rating after picking `picked`: picking the current rating clears it.
#[must_use]
pub fn toggled(current: Option<u8>, picked: u8) -> Option<u8> {
    (current != Some(picked)).then_some(picked.min(MAX))
}

/// A rating as words, such as "3.5 stars", for menus.
#[must_use]
pub fn label(value: u8) -> String {
    let whole = value / 2;
    match (whole, value % 2 == 1) {
        (0, true) => "Half a star".to_owned(),
        (1, false) => "1 star".to_owned(),
        (whole, true) => format!("{whole}.5 stars"),
        (whole, false) => format!("{whole} stars"),
    }
}

/// Pointer state of one star widget.
#[derive(Debug, Default)]
struct StarState {
    /// The value under the pointer.
    hover: Option<u8>,
    /// The value last set by this press, so a drag sets each value once.
    pressed: Option<u8>,
}

/// Called with the new rating, `None` to clear it.
pub type OnRate = Rc<dyn Fn(Option<u8>, &mut Window, &mut App)>;

/// Five stars `size` pixels wide showing `value` (0 to 10).
///
/// Without `on_rate` they only display the rating.
pub fn stars(
    id: impl Into<ElementId>,
    value: Option<u8>,
    size: f32,
    on_rate: Option<OnRate>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let id = id.into();
    let state = window.use_keyed_state(id.clone(), cx, |_, _| StarState::default());
    let hover = on_rate.as_ref().and(state.read(cx).hover);
    let shown = hover.unwrap_or_else(|| value.unwrap_or(0));
    let color = if hover.is_some() {
        palette.accent.alpha(0.75)
    } else {
        palette.accent
    };
    let leave = state.clone();
    div()
        .id(id)
        .flex()
        .flex_none()
        .items_center()
        .gap(px(1.0))
        .on_hover(move |hovered, _, cx| {
            if !hovered {
                leave.update(cx, |state, cx| {
                    state.hover = None;
                    state.pressed = None;
                    cx.notify();
                });
            }
        })
        .children((0..STARS).map(|star| {
            let glyph = match star_fill(shown, star) {
                Fill::Full => Some(Icon::Star),
                Fill::Half => Some(Icon::StarHalf),
                Fill::Empty => None,
            };
            let mut cell = div()
                .relative()
                .size(px(size))
                .flex_none()
                .child(icon(Icon::StarOutline, size, palette.fg3))
                .children(
                    glyph.map(|glyph| div().absolute().inset_0().child(icon(glyph, size, color))),
                );
            if let Some(on_rate) = &on_rate {
                for right in [false, true] {
                    cell = cell.child(half(star, right, size, value, &state, on_rate));
                }
            }
            cell
        }))
        .into_any_element()
}

/// The pointer target over one half of a star.
fn half(
    star: u8,
    right: bool,
    size: f32,
    value: Option<u8>,
    state: &gpui::Entity<StarState>,
    on_rate: &OnRate,
) -> impl IntoElement {
    let picked = half_value(star, right);
    let (hovering, pressing, dragging) = (state.clone(), state.clone(), state.clone());
    let (press, drag) = (Rc::clone(on_rate), Rc::clone(on_rate));
    div()
        .id(ElementId::Integer(u64::from(picked)))
        .absolute()
        .top_0()
        .h_full()
        .w(px(size / 2.0))
        .left(px(if right { size / 2.0 } else { 0.0 }))
        .cursor_pointer()
        .on_hover(move |hovered, _, cx| {
            if *hovered {
                hovering.update(cx, |state, cx| {
                    state.hover = Some(picked);
                    cx.notify();
                });
            }
        })
        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
            // The row under the stars must not treat this as its own click.
            cx.stop_propagation();
            pressing.update(cx, |state, _| state.pressed = Some(picked));
            press(toggled(value, picked), window, cx);
        })
        .on_click(|_, _, cx| cx.stop_propagation())
        .on_mouse_move(move |event, window, cx| {
            if event.pressed_button != Some(MouseButton::Left) {
                return;
            }
            let fresh = dragging.update(cx, |state, cx| {
                state.hover = Some(picked);
                cx.notify();
                state.pressed.replace(picked) != Some(picked)
            });
            if fresh {
                drag(Some(picked), window, cx);
            }
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fills_follow_half_star_values() {
        assert_eq!(star_fill(0, 0), Fill::Empty);
        assert_eq!(star_fill(1, 0), Fill::Half);
        assert_eq!(star_fill(2, 0), Fill::Full);
        assert_eq!(star_fill(7, 2), Fill::Full);
        assert_eq!(star_fill(7, 3), Fill::Half);
        assert_eq!(star_fill(7, 4), Fill::Empty);
        assert_eq!(star_fill(MAX, 4), Fill::Full);
    }

    #[test]
    fn halves_pick_odd_and_even_values() {
        assert_eq!(half_value(0, false), 1);
        assert_eq!(half_value(0, true), 2);
        assert_eq!(half_value(4, true), MAX);
    }

    #[test]
    fn picking_the_current_rating_clears_it() {
        assert_eq!(toggled(Some(6), 6), None);
        assert_eq!(toggled(Some(6), 7), Some(7));
        assert_eq!(toggled(None, 12), Some(MAX));
    }

    #[test]
    fn labels_read_naturally() {
        assert_eq!(label(1), "Half a star");
        assert_eq!(label(2), "1 star");
        assert_eq!(label(7), "3.5 stars");
        assert_eq!(label(10), "5 stars");
    }
}
