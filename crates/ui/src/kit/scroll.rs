//! Native vertical scrollbar supporting `ScrollHandle`, `UniformListScrollHandle`,
//! `ListState`, and custom `ScrollbarHandle` implementations.

use std::cell::Cell;
use std::fmt;
use std::rc::Rc;

use gpui::{
    App, Bounds, Corners, Element, ElementId, GlobalElementId, Hitbox, HitboxBehavior,
    InspectorElementId, LayoutId, ListState, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Pixels, Point, Position, ScrollHandle, Size, Style,
    UniformListScrollHandle, Window, fill, point, px, relative, size,
};

use crate::theme::palette;

/// Total width of the scrollbar hit lane.
const TRACK_WIDTH: Pixels = px(12.0);
/// Resting thumb width.
const THUMB_WIDTH: Pixels = px(6.0);
/// Hovered or dragged thumb width.
const THUMB_HOVER_WIDTH: Pixels = px(8.0);
/// Minimum thumb height so long lists remain easy to grab.
const MIN_THUMB_HEIGHT: Pixels = px(28.0);
/// Padding above, below, and to the right of the thumb inside its lane.
const THUMB_INSET: Pixels = px(3.0);

/// When the scrollbar should be visible.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScrollbarMode {
    /// Always visible whenever content overflows.
    #[default]
    Always,
}

/// Abstracts GPUI scroll handles for [`Scrollbar`].
pub trait ScrollbarHandle: 'static {
    /// Bounds of the scrollable viewport.
    fn viewport_bounds(&self) -> Bounds<Pixels>;
    /// Current scroll offset (negative as content scrolls down).
    fn offset(&self) -> Point<Pixels>;
    /// Total size of the scrollable content.
    fn content_size(&self) -> Size<Pixels>;
    /// Sets the scroll offset.
    fn set_offset(&self, offset: Point<Pixels>);
    /// Called when the user starts dragging the thumb.
    fn start_drag(&self) {}
    /// Called when the user finishes dragging the thumb.
    fn end_drag(&self) {}
}

impl ScrollbarHandle for ScrollHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        self.offset()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.set_offset(offset);
    }

    fn content_size(&self) -> Size<Pixels> {
        (self.max_offset() + self.bounds().size.into()).into()
    }
}

impl ScrollbarHandle for UniformListScrollHandle {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        self.0.borrow().base_handle.bounds()
    }

    fn offset(&self) -> Point<Pixels> {
        self.0.borrow().base_handle.offset()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.0.borrow_mut().base_handle.set_offset(offset);
    }

    fn content_size(&self) -> Size<Pixels> {
        let base_handle = &self.0.borrow().base_handle;
        (base_handle.max_offset() + base_handle.bounds().size.into()).into()
    }
}

impl ScrollbarHandle for ListState {
    fn viewport_bounds(&self) -> Bounds<Pixels> {
        ListState::viewport_bounds(self)
    }

    fn offset(&self) -> Point<Pixels> {
        self.scroll_px_offset_for_scrollbar()
    }

    fn set_offset(&self, offset: Point<Pixels>) {
        self.set_offset_from_scrollbar(offset);
    }

    fn content_size(&self) -> Size<Pixels> {
        self.viewport_bounds().size + self.max_offset_for_scrollbar().into()
    }

    fn start_drag(&self) {
        self.scrollbar_drag_started();
    }

    fn end_drag(&self) {
        self.scrollbar_drag_ended();
    }
}

/// Persistent drag and hover state across frames for one scrollbar element.
#[derive(Default)]
struct DragState {
    dragging: Rc<Cell<bool>>,
    grab_offset_y: Rc<Cell<f32>>,
    hovered: Rc<Cell<bool>>,
}

/// A vertical overlay scrollbar positioned on the right edge of its container.
pub struct Scrollbar {
    id: ElementId,
    handle: Rc<dyn ScrollbarHandle>,
    viewport_from_layout: bool,
    mode: ScrollbarMode,
}

impl fmt::Debug for Scrollbar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrollbar")
            .field("id", &self.id)
            .field("viewport_from_layout", &self.viewport_from_layout)
            .field("mode", &self.mode)
            .finish_non_exhaustive()
    }
}

impl Scrollbar {
    /// Creates a vertical scrollbar bound to `handle`.
    pub fn vertical<H: ScrollbarHandle + Clone>(handle: &H) -> Self {
        Self {
            id: ElementId::Name("scrollbar".into()),
            handle: Rc::new(handle.clone()),
            viewport_from_layout: false,
            mode: ScrollbarMode::Always,
        }
    }

    /// Gives this scrollbar an explicit element ID.
    #[must_use]
    pub fn id(mut self, id: impl Into<ElementId>) -> Self {
        self.id = id.into();
        self
    }

    /// Uses the element's laid-out bounds as the track viewport rather than the
    /// handle's reported viewport bounds.
    #[must_use]
    pub fn viewport_from_layout(mut self) -> Self {
        self.viewport_from_layout = true;
        self
    }

    /// Sets the visibility mode.
    #[must_use]
    pub fn mode(mut self, mode: ScrollbarMode) -> Self {
        self.mode = mode;
        self
    }
}

/// Prepaint geometry for [`Scrollbar`].
#[derive(Debug)]
pub struct ScrollbarPrepaint {
    hitbox: Hitbox,
    track_bounds: Bounds<Pixels>,
    thumb_bounds: Option<Bounds<Pixels>>,
    max_scroll: f32,
    travel: f32,
}

impl Element for Scrollbar {
    type RequestLayoutState = ();
    type PrepaintState = ScrollbarPrepaint;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static core::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style {
            position: Position::Absolute,
            ..Default::default()
        };
        style.inset.top = px(0.0).into();
        style.inset.bottom = px(0.0).into();
        style.inset.right = px(0.0).into();
        style.size.width = TRACK_WIDTH.into();
        style.size.height = relative(1.0).into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        _cx: &mut App,
    ) -> Self::PrepaintState {
        let viewport_h = if self.viewport_from_layout {
            f32::from(bounds.size.height)
        } else {
            f32::from(self.handle.viewport_bounds().size.height)
        };
        let content_h = f32::from(self.handle.content_size().height);
        let max_scroll = (content_h - viewport_h).max(0.0);

        let track_top = f32::from(bounds.origin.y + THUMB_INSET);
        let track_h = (f32::from(bounds.size.height) - 2.0 * f32::from(THUMB_INSET)).max(0.0);

        let (thumb_bounds, travel) = if max_scroll > 1.0 && track_h > 4.0 && content_h > 0.0 {
            let ratio = (viewport_h / content_h).clamp(0.0, 1.0);
            let thumb_h = (track_h * ratio)
                .max(f32::from(MIN_THUMB_HEIGHT))
                .min(track_h);
            let travel = (track_h - thumb_h).max(0.0);
            let scroll_y = (-f32::from(self.handle.offset().y)).clamp(0.0, max_scroll);
            let progress = if max_scroll > 0.0 {
                scroll_y / max_scroll
            } else {
                0.0
            };
            let thumb_y = track_top + travel * progress;

            let expanded = id.is_some_and(|gid| {
                window.with_element_state(gid, |state: Option<DragState>, _| {
                    let state = state.unwrap_or_default();
                    let active = state.dragging.get() || state.hovered.get();
                    (active, state)
                })
            });
            let width = if expanded {
                THUMB_HOVER_WIDTH
            } else {
                THUMB_WIDTH
            };
            let thumb_x = bounds.right() - THUMB_INSET - width;
            let rect = Bounds::new(point(thumb_x, px(thumb_y)), size(width, px(thumb_h)));
            (Some(rect), travel)
        } else {
            (None, 0.0)
        };

        let hitbox = window.insert_hitbox(
            bounds,
            if thumb_bounds.is_some() {
                HitboxBehavior::BlockMouseExceptScroll
            } else {
                HitboxBehavior::Normal
            },
        );

        ScrollbarPrepaint {
            hitbox,
            track_bounds: bounds,
            thumb_bounds,
            max_scroll,
            travel,
        }
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        _bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let Some(gid) = id else {
            return;
        };
        let Some(thumb_bounds) = prepaint.thumb_bounds else {
            let was_dragging = window.with_element_state(gid, |state: Option<DragState>, _| {
                let state = state.unwrap_or_default();
                state.hovered.set(false);
                (state.dragging.replace(false), state)
            });
            if was_dragging {
                self.handle.end_drag();
            }
            return;
        };

        let (dragging, grab_offset_y, hovered) =
            window.with_element_state(gid, |state: Option<DragState>, _| {
                let state = state.unwrap_or_default();
                let refs = (
                    Rc::clone(&state.dragging),
                    Rc::clone(&state.grab_offset_y),
                    Rc::clone(&state.hovered),
                );
                (refs, state)
            });

        let palette = palette(cx);
        let color = if dragging.get() {
            palette.fg.alpha(0.42)
        } else if hovered.get() {
            palette.fg.alpha(0.30)
        } else {
            palette.fg.alpha(0.18)
        };

        let radius = thumb_bounds.size.width / 2.0;
        window.paint_quad(fill(thumb_bounds, color).corner_radii(Corners::all(radius)));

        let track_bounds = prepaint.track_bounds;
        let track_top = f32::from(track_bounds.origin.y + THUMB_INSET);
        let max_scroll = prepaint.max_scroll;
        let travel = prepaint.travel;
        let hitbox = prepaint.hitbox.clone();

        // Mouse down on thumb or track.
        {
            let handle = Rc::clone(&self.handle);
            let dragging = Rc::clone(&dragging);
            let grab_offset_y = Rc::clone(&grab_offset_y);
            window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                if phase != gpui::DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if !hitbox.is_hovered(window) {
                    return;
                }
                cx.stop_propagation();
                window.prevent_default();
                dragging.set(true);
                handle.start_drag();

                let y = f32::from(event.position.y);
                if thumb_bounds.contains(&event.position) {
                    grab_offset_y.set(y - f32::from(thumb_bounds.origin.y));
                } else {
                    let half = f32::from(thumb_bounds.size.height) / 2.0;
                    grab_offset_y.set(half);
                    if travel > 0.0 {
                        let ratio = ((y - track_top - half) / travel).clamp(0.0, 1.0);
                        let mut offset = handle.offset();
                        offset.y = px(-ratio * max_scroll);
                        handle.set_offset(offset);
                    }
                }
                window.refresh();
            });
        }

        // Hover and drag move.
        {
            let handle = Rc::clone(&self.handle);
            let dragging = Rc::clone(&dragging);
            let grab_offset_y = Rc::clone(&grab_offset_y);
            let hovered = Rc::clone(&hovered);
            let hitbox = prepaint.hitbox.clone();
            window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, _cx| {
                if phase != gpui::DispatchPhase::Bubble {
                    return;
                }
                let now_hovered = hitbox.is_hovered(window);
                if now_hovered != hovered.get() {
                    hovered.set(now_hovered);
                    window.refresh();
                }
                if dragging.get() {
                    if event.pressed_button != Some(MouseButton::Left) {
                        dragging.set(false);
                        handle.end_drag();
                        window.refresh();
                        return;
                    }
                    if travel > 0.0 {
                        let y = f32::from(event.position.y) - grab_offset_y.get();
                        let ratio = ((y - track_top) / travel).clamp(0.0, 1.0);
                        let mut offset = handle.offset();
                        offset.y = px(-ratio * max_scroll);
                        handle.set_offset(offset);
                        window.refresh();
                    }
                }
            });
        }

        // Mouse up ends drag.
        {
            let handle = Rc::clone(&self.handle);
            let dragging = Rc::clone(&dragging);
            window.on_mouse_event(move |event: &MouseUpEvent, phase, window, _cx| {
                if phase != gpui::DispatchPhase::Bubble || event.button != MouseButton::Left {
                    return;
                }
                if dragging.get() {
                    dragging.set(false);
                    handle.end_drag();
                    window.refresh();
                }
            });
        }
    }
}
