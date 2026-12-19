//! A horizontal slider that snaps to a few labeled stops.

// Rust guideline compliant 2026-10-09

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, ElementId, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, SharedString, Styled as _, Window,
    div, px, relative,
};

use crate::{components::pointer::fraction, theme::Palette};

/// Edge of the round knob.
const KNOB: f32 = 18.0;
/// Thickness of the track.
const TRACK: f32 = 4.0;
/// Edge of the dot marking each stop.
const DOT: f32 = 6.0;
/// Height of the band holding the track and knob, which takes the pointer.
const RAIL: f32 = 24.0;
/// Width of the box each stop's label is centered in.
const LABEL: f32 = 36.0;
/// Height of the label row under the track.
const LABELS: f32 = 18.0;

/// Index of the stop nearest `fraction` along a slider of `stops` evenly spaced stops.
#[must_use]
pub fn nearest_stop(fraction: f32, stops: usize) -> usize {
    if stops < 2 {
        return 0;
    }
    #[expect(clippy::cast_precision_loss, reason = "a handful of stops")]
    let last = (stops - 1) as f32;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "rounded within 0..=last"
    )]
    let stop = (fraction.clamp(0.0, 1.0) * last).round() as usize;
    stop
}

/// Where stop `index` of `stops` sits along the track, from 0 to 1.
fn position(index: usize, stops: usize) -> f32 {
    if stops < 2 {
        return 0.0;
    }
    #[expect(clippy::cast_precision_loss, reason = "a handful of stops")]
    let at = index as f32 / (stops - 1) as f32;
    at
}

/// A slider over `labels`, with stop `selected` chosen.
///
/// Clicking or dragging along it calls `on_pick` with the nearest stop's index.
/// `dragging` outlives the frame, held by the view drawing the slider, so a drag
/// carries on across the redraws its own picks cause.
pub fn tick_slider(
    id: impl Into<ElementId>,
    labels: &[SharedString],
    selected: usize,
    dragging: &Rc<Cell<bool>>,
    palette: &Palette,
    on_pick: impl Fn(usize, &mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let stops = labels.len();
    let selected = selected.min(stops.saturating_sub(1));
    let at = position(selected, stops);
    // The track's bounds, recorded at paint.
    let track: Rc<Cell<Bounds<Pixels>>> = Rc::default();
    let dragging = Rc::clone(dragging);
    let on_pick = Rc::new(on_pick);

    let dots = (0..stops).map(|index| {
        let reached = index <= selected;
        div()
            .absolute()
            .top(px((TRACK - DOT) / 2.0))
            .left(relative(position(index, stops)))
            .ml(px(-DOT / 2.0))
            .size(px(DOT))
            .rounded_full()
            .bg(if reached {
                palette.accent
            } else {
                palette.fg2.opacity(0.5)
            })
    });
    let rail = div()
        .relative()
        .h(px(TRACK))
        .rounded_full()
        .bg(palette.bg3)
        .child({
            let track = Rc::clone(&track);
            gpui::canvas(move |bounds, _, _| track.set(bounds), |_, (), _, _| {})
                .absolute()
                .inset_0()
        })
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(at))
                .rounded_full()
                .bg(palette.accent),
        )
        .children(dots)
        .child(
            div()
                .absolute()
                .top(px((TRACK - KNOB) / 2.0))
                .left(relative(at))
                .ml(px(-KNOB / 2.0))
                .size(px(KNOB))
                .rounded_full()
                .bg(palette.fg)
                .border_4()
                .border_color(palette.accent)
                .shadow_sm(),
        );
    let label_row = labels.iter().enumerate().map(|(index, label)| {
        div()
            .absolute()
            .top_0()
            .left(relative(position(index, stops)))
            .ml(px(-LABEL / 2.0))
            .w(px(LABEL))
            .text_center()
            .text_size(crate::layout::font(12.0))
            .text_color(if index == selected {
                palette.fg
            } else {
                palette.fg2
            })
            .child(label.clone())
    });

    let pick_at = {
        let track = Rc::clone(&track);
        let on_pick = Rc::clone(&on_pick);
        move |position, window: &mut Window, cx: &mut App| {
            let stop = nearest_stop(fraction(track.get(), position, false), stops);
            if stop != selected {
                on_pick(stop, window, cx);
            }
        }
    };
    let pick_at = Rc::new(pick_at);
    div()
        .id(id)
        .w_full()
        // Room for the knob's half beyond the first and last stops.
        .px(px(LABEL / 2.0))
        .cursor_pointer()
        .on_mouse_down(MouseButton::Left, {
            let pick_at = Rc::clone(&pick_at);
            let dragging = Rc::clone(&dragging);
            move |event: &MouseDownEvent, window, cx| {
                dragging.set(true);
                pick_at(event.position, window, cx);
            }
        })
        .on_mouse_move({
            let pick_at = Rc::clone(&pick_at);
            let dragging = Rc::clone(&dragging);
            move |event: &MouseMoveEvent, window, cx| {
                if dragging.get() && event.pressed_button == Some(MouseButton::Left) {
                    pick_at(event.position, window, cx);
                }
            }
        })
        .on_mouse_up_out(MouseButton::Left, {
            let dragging = Rc::clone(&dragging);
            move |_: &MouseUpEvent, _, _| dragging.set(false)
        })
        .on_mouse_up(MouseButton::Left, move |_: &MouseUpEvent, _, _| {
            dragging.set(false);
        })
        .child(
            div()
                .h(px(RAIL))
                .flex()
                .flex_col()
                .justify_center()
                .child(rail),
        )
        .child(div().relative().h(px(LABELS)).children(label_row))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pointer_picks_the_nearest_stop() {
        assert_eq!(nearest_stop(0.0, 4), 0);
        assert_eq!(nearest_stop(0.16, 4), 0);
        assert_eq!(nearest_stop(0.17, 4), 1);
        assert_eq!(nearest_stop(0.5, 4), 2);
        assert_eq!(nearest_stop(1.0, 4), 3);
        assert_eq!(nearest_stop(-3.0, 4), 0);
        assert_eq!(nearest_stop(7.0, 4), 3);
        assert_eq!(nearest_stop(0.9, 1), 0);
    }
}
