//! Pointer drags that keep tracking outside the element they started on, and element bounds.

// Rust guideline compliant 2026-10-09

use std::{cell::Cell, rc::Rc};

use gpui::{
    App, Bounds, Context, DispatchPhase, Entity, IntoElement, MouseMoveEvent, MouseUpEvent, Pixels,
    Point, Styled as _, Window, canvas,
};

/// What a view does with the pointer during a drag.
pub type DragHandler<V> = fn(&mut V, Point<Pixels>, &mut Window, &mut Context<V>);

/// Forwards every pointer move and the release to `view` while `active`.
///
/// Placed anywhere in the view's tree; it has no size and paints nothing.
pub fn capture<V: 'static>(
    view: Entity<V>,
    active: bool,
    on_move: DragHandler<V>,
    on_up: DragHandler<V>,
) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |_, (), window: &mut Window, _: &mut App| {
            if !active {
                return;
            }
            let moving = view.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    moving.update(cx, |view, cx| on_move(view, event.position, window, cx));
                }
            });
            let releasing = view.clone();
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
                if phase == DispatchPhase::Capture {
                    releasing.update(cx, |view, cx| on_up(view, event.position, window, cx));
                }
            });
        },
    )
    .absolute()
    .size_0()
}

/// Bounds an element had when last laid out, shared with the view that draws it.
pub type Measured = Rc<Cell<Bounds<Pixels>>>;

/// Fills its relatively positioned parent and records the parent's bounds into `into`.
pub fn measure(into: &Measured) -> impl IntoElement {
    let into = Rc::clone(into);
    canvas(move |bounds, _, _| into.set(bounds), |_, (), _, _| {})
        .absolute()
        .inset_0()
}

/// Where `position` falls along `bounds`, from 0 at the start to 1 at the end.
#[must_use]
pub fn fraction(bounds: Bounds<Pixels>, position: Point<Pixels>, vertical: bool) -> f32 {
    let (start, length, at) = if vertical {
        // Vertical sliders grow upward.
        (bounds.bottom(), -bounds.size.height, position.y)
    } else {
        (bounds.left(), bounds.size.width, position.x)
    };
    if length == Pixels::ZERO {
        return 0.0;
    }
    ((at - start) / length).clamp(0.0, 1.0)
}
