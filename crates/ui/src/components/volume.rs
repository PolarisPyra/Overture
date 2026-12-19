//! The volume button and the vertical slider that opens above it.

// Rust guideline compliant 2026-10-09

use std::rc::Rc;

use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent,
    ParentElement as _, Pixels, Point, Render, ScrollDelta, ScrollEvent,
    StatefulInteractiveElement as _, Styled as _, Window, deferred, div,
    prelude::FluentBuilder as _, px, relative,
};

use crate::{
    assets::Icon,
    components::{
        controls::inset_key,
        glass,
        pointer::{Measured, capture, fraction, measure},
    },
    store::Store,
    theme::palette,
    tokens::{RADIUS_CARD, TRANSPORT_BUTTON, VOLUME_STEP},
};

/// Width of the slider popup.
const POPUP_WIDTH: f32 = 40.0;
/// Height of the slider popup.
const POPUP_HEIGHT: f32 = 150.0;
/// Gap between the button and the popup.
const POPUP_GAP: f32 = 8.0;
/// Inset of the rail from the popup's top and bottom.
const RAIL_INSET: f32 = 16.0;
/// Thickness of the rail.
const RAIL: f32 = 5.0;
/// Diameter of the knob.
const KNOB: f32 = 16.0;
/// Glyph size on the key, as a share of its diameter.
///
/// A little under the other keys' share: the speaker and its waves are wider
/// than their glyphs.
const KEY_GLYPH: f32 = 0.45;
/// Pixels of touchpad scrolling that make one volume step.
const PIXELS_PER_STEP: f32 = 20.0;
/// Below this the quieter speaker icon shows.
const LOW: f32 = 0.5;

/// The volume control of the player bar.
pub struct Volume {
    store: Entity<Store>,
    open: bool,
    dragging: bool,
    rail: Measured,
    button: Measured,
    /// Diameter of the key, which the player bar scales with its other keys.
    edge: f32,
}

impl std::fmt::Debug for Volume {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Volume")
            .field("open", &self.open)
            .field("dragging", &self.dragging)
            .finish_non_exhaustive()
    }
}

impl Volume {
    /// A volume control for the store's player.
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            open: false,
            dragging: false,
            rail: Measured::default(),
            button: Measured::default(),
            edge: TRANSPORT_BUTTON,
        }
    }

    /// Sets the key's diameter in pixels.
    pub fn set_edge(&mut self, edge: f32, cx: &mut Context<Self>) {
        if self.edge != edge {
            self.edge = edge;
            cx.notify();
        }
    }

    fn set(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        let level = fraction(self.rail.get(), position, true);
        self.store
            .update(cx, |store, cx| store.set_volume(level, cx));
    }

    fn moved(&mut self, position: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        self.set(position, cx);
    }

    fn released(&mut self, position: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        self.set(position, cx);
        self.dragging = false;
        cx.notify();
    }

    fn scrolled(&mut self, event: &ScrollEvent, _: &mut Window, cx: &mut Context<Self>) {
        let steps = match event.delta {
            ScrollDelta::Lines(lines) => lines.y,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y) / PIXELS_PER_STEP,
        };
        if steps != 0.0 {
            self.store.update(cx, |store, cx| {
                let level = store.player.volume + steps * VOLUME_STEP;
                store.set_volume(level.clamp(0.0, 1.0), cx);
            });
        }
    }
}

impl Render for Volume {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let light = glass::is_light(&palette);
        let edge = self.edge;
        let level = self.store.read(cx).player.volume;
        let glyph = if level <= 0.0 {
            Icon::Mute
        } else if level < LOW {
            Icon::VolumeLow
        } else {
            Icon::Volume
        };
        let popup = self.open.then(|| {
            let button = Rc::clone(&self.button);
            deferred(
                div()
                    .id("volume-popup")
                    .occlude()
                    .absolute()
                    .bottom(px(edge + POPUP_GAP))
                    .left(px((edge - POPUP_WIDTH) / 2.0))
                    .w(px(POPUP_WIDTH))
                    .h(px(POPUP_HEIGHT))
                    .py(px(RAIL_INSET))
                    .flex()
                    .justify_center()
                    .rounded(px(RADIUS_CARD))
                    .bg(palette.bg3)
                    .border_1()
                    .border_color(palette.line)
                    .shadow_lg()
                    .on_mouse_down_out(cx.listener(move |this, event: &MouseDownEvent, _, cx| {
                        // The button toggles the popup itself.
                        if !button.get().contains(&event.position) {
                            this.open = false;
                            cx.notify();
                        }
                    }))
                    .on_scroll(cx.listener(Self::scrolled))
                    .child(
                        div()
                            .id("volume-rail")
                            .relative()
                            .w(px(KNOB))
                            .h_full()
                            .flex()
                            .justify_center()
                            .cursor_pointer()
                            .child(measure(&self.rail))
                            .child(
                                glass::sunk(div(), light)
                                    .relative()
                                    .w(px(RAIL))
                                    .h_full()
                                    .rounded_full()
                                    .child(
                                        div()
                                            .absolute()
                                            .bottom_0()
                                            .left_0()
                                            .right_0()
                                            .h(relative(level))
                                            .rounded_full()
                                            .bg(palette.accent)
                                            .shadow(vec![glass::halo(palette.accent, 0.5, 6.0)]),
                                    ),
                            )
                            .child(
                                glass::knob(KNOB, light)
                                    .absolute()
                                    .left_0()
                                    .bottom(relative(level))
                                    .mb(px(-KNOB / 2.0)),
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|this, event: &MouseDownEvent, _, cx| {
                                    cx.stop_propagation();
                                    this.dragging = true;
                                    this.set(event.position, cx);
                                }),
                            ),
                    ),
            )
            .with_priority(1)
        });
        div()
            .relative()
            .flex_none()
            .child(capture(
                cx.entity(),
                self.dragging,
                Self::moved,
                Self::released,
            ))
            .child(
                inset_key(
                    "volume",
                    glyph,
                    edge,
                    (edge * KEY_GLYPH).round(),
                    self.open,
                    &palette,
                )
                .child(measure(&self.button))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.open = !this.open;
                    cx.notify();
                }))
                .on_scroll(cx.listener(Self::scrolled)),
            )
            .when_some(popup, |this, popup| this.child(popup))
    }
}
