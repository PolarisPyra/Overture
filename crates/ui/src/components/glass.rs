//! Shared styling for the player and album panel.

// Rust guideline compliant 2026-10-09

use gpui::{BoxShadow, Div, Hsla, ParentElement as _, Styled, div, point, px};

use crate::theme::Palette;

/// Whether `palette`'s bar is light, which glass darkens rather than lightens.
#[must_use]
pub fn is_light(palette: &Palette) -> bool {
    palette.bg2.l > 0.5
}

/// A slider's knob, `edge` pixels wide: a flat white disc that centers its child.
///
/// It casts no shadow and has no glow; a hairline keeps its edge visible on a
/// light bar. The caller positions it.
#[must_use]
pub fn knob(edge: f32, light: bool) -> Div {
    div()
        .size(px(edge))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded_full()
        // A touch grayer toward the bottom, so the disc reads as domed.
        .bg(gpui::linear_gradient(
            180.,
            gpui::linear_color_stop(gpui::white(), 0.),
            gpui::linear_color_stop(gpui::hsla(0.67, 0.1, 0.9, 1.), 1.),
        ))
        .border_1()
        .border_color(gpui::hsla(0., 0., 0., if light { 0.16 } else { 0. }))
}

/// Styles `well` as a groove sunk into the bar: shaded inside, lit along its lower lip.
///
/// The caller rounds it and gives it a size.
#[must_use]
pub fn sunk(well: Div, light: bool) -> Div {
    // A light bar needs a fainter shade and a brighter lip for the same depth.
    let (fill, shade, lip) = if light {
        (0.06, 0.16, 0.9)
    } else {
        (0.26, 0.5, 0.07)
    };
    well.bg(gpui::hsla(0., 0., 0., fill)).shadow(vec![
        BoxShadow {
            color: gpui::hsla(0., 0., 0., shade),
            offset: point(px(0.), px(1.)),
            blur_radius: px(2.),
            spread_radius: px(0.),
            inset: true,
        },
        BoxShadow {
            color: gpui::hsla(0., 0., 1., lip),
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(0.),
            inset: false,
        },
    ])
}

/// Styles `plate` as set flush into its surface: a dark seam around it, a lit lip under it.
///
/// For something too large for a well of its own, such as a cover. The caller
/// rounds it and gives it a size.
#[must_use]
pub fn seated<E: Styled>(plate: E, light: bool) -> E {
    let (seam, lip) = if light { (0.14, 0.9) } else { (0.45, 0.08) };
    // The lip is the seam's outline moved down a pixel, so it shows only below.
    plate.shadow(vec![
        BoxShadow {
            color: gpui::hsla(0., 0., 1., lip),
            offset: point(px(0.), px(1.)),
            blur_radius: px(0.),
            spread_radius: px(1.),
            inset: false,
        },
        BoxShadow {
            color: gpui::hsla(0., 0., 0., seam),
            offset: point(px(0.), px(0.)),
            blur_radius: px(0.),
            spread_radius: px(1.),
            inset: false,
        },
    ])
}

/// A groove cut down a surface: a dark hairline with a lit one beside it.
///
/// It is two pixels wide; the caller gives it a height.
#[must_use]
pub fn groove(light: bool) -> Div {
    let (shade, shine) = if light { (0.14, 0.9) } else { (0.4, 0.08) };
    div()
        .flex()
        .flex_none()
        .child(div().w(px(1.0)).h_full().bg(gpui::hsla(0., 0., 0., shade)))
        .child(div().w(px(1.0)).h_full().bg(gpui::hsla(0., 0., 1., shine)))
}

/// A soft glow of `color` around something lit.
#[must_use]
pub fn halo(color: Hsla, strength: f32, blur: f32) -> BoxShadow {
    BoxShadow {
        color: color.alpha(strength),
        offset: point(px(0.), px(0.)),
        blur_radius: px(blur),
        spread_radius: px(0.),
        inset: false,
    }
}
