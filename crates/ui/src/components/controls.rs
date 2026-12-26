//! Buttons, headings, selects and switches shared by every view.

// Rust guideline compliant 2026-10-09

use gpui::{
    AnyElement, App, Context, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};

use crate::{
    assets::{Icon, bold_icon, icon},
    components::glass,
    kit::menu::{DropdownMenu as _, PopupMenu},
    theme::Palette,
    tokens::{
        ACTION, ACTION_PRIMARY, ICON, ICON_BUTTON, ICON_SMALL, PILL, RADIUS, TEXT_CAPTION, TEXT_H1,
        TEXT_H2, TEXT_SMALL,
    },
};

/// Weight of row titles and navigation links.
pub const WEIGHT_TITLE: FontWeight = FontWeight::MEDIUM;
/// Weight of section headings.
pub const WEIGHT_HEADING: FontWeight = FontWeight::SEMIBOLD;
/// Weight of page titles.
pub const WEIGHT_PAGE: FontWeight = FontWeight::MEDIUM;

/// A round, borderless icon button that shows a background on hover.
pub fn icon_button(
    id: impl Into<ElementId>,
    glyph: Icon,
    color: gpui::Hsla,
    palette: &Palette,
) -> Stateful<Div> {
    sized_button(id, glyph, ICON_BUTTON, ICON_SMALL, color, palette)
}

/// A round icon button of edge `edge` with an icon of `glyph_size`.
pub fn sized_button(
    id: impl Into<ElementId>,
    glyph: Icon,
    edge: f32,
    glyph_size: f32,
    color: gpui::Hsla,
    palette: &Palette,
) -> Stateful<Div> {
    sized_button_with_hover(id, glyph, edge, glyph_size, color, palette.bg3)
}

/// A round icon button with an explicit hover color.
pub fn sized_button_with_hover(
    id: impl Into<ElementId>,
    glyph: Icon,
    edge: f32,
    glyph_size: f32,
    color: gpui::Hsla,
    hover: gpui::Hsla,
) -> Stateful<Div> {
    div()
        .id(id)
        .size(px(edge))
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(icon(glyph, glyph_size, color))
}

/// A borderless key whose glyph looks engraved into the bar.
///
/// No tile sits behind it: a dark copy of the glyph peeks out above it and a
/// faint light copy below, like a cut in the bar catching light from above.
/// Off, the glyph is gray and brightens on hover; switched `on`, it takes the
/// accent.
pub fn inset_key(
    id: impl Into<SharedString>,
    glyph: Icon,
    edge: f32,
    glyph_size: f32,
    on: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let draw = match glyph {
        Icon::Prev | Icon::Next | Icon::PlayLine | Icon::PauseLine => icon,
        _ => bold_icon,
    };
    let (color, hover) = if on {
        (palette.accent, palette.accent)
    } else {
        (palette.fg2, palette.fg)
    };
    // Light surfaces need a fainter shadow and a stronger highlight for the same depth.
    let (shade, shine) = if glass::is_light(palette) {
        (
            gpui::hsla(0.0, 0.0, 0.0, 0.2),
            gpui::hsla(0.0, 0.0, 1.0, 0.95),
        )
    } else {
        (
            gpui::hsla(0.0, 0.0, 0.0, 0.65),
            gpui::hsla(0.0, 0.0, 1.0, 0.09),
        )
    };
    // One pixel each way reads as depth without looking like a doubled glyph.
    let offset = px(1.0);
    let id: SharedString = id.into();
    div()
        .id(id.clone())
        .group(id.clone())
        .size(px(edge))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer()
        // Dims like a key going down under the finger.
        .active(|style| style.opacity(0.78))
        .child(
            div()
                .relative()
                .size(px(glyph_size))
                .child(
                    draw(glyph, glyph_size, shade)
                        .absolute()
                        .left_0()
                        .top(-offset),
                )
                .child(
                    draw(glyph, glyph_size, shine)
                        .absolute()
                        .left_0()
                        .top(offset),
                )
                .child(
                    draw(glyph, glyph_size, color)
                        .absolute()
                        .left_0()
                        .top_0()
                        .group_hover(id, move |style| style.text_color(hover)),
                ),
        )
}

/// A round header action; the primary one is larger and filled with the accent.
pub fn action(
    id: impl Into<ElementId>,
    glyph: Icon,
    primary: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let base = div()
        .id(id)
        .flex_none()
        .rounded_full()
        .flex()
        .items_center()
        .justify_center()
        .cursor_pointer();
    if primary {
        let hover = palette.accent.alpha(0.85);
        base.size(px(ACTION_PRIMARY))
            .bg(palette.accent)
            .hover(move |style| style.bg(hover))
            .child(icon(glyph, ICON, palette.on_accent))
    } else {
        let hover = palette.bg4;
        base.size(px(ACTION))
            .bg(palette.bg3)
            .border_1()
            .border_color(palette.line)
            .hover(move |style| style.bg(hover))
            .child(icon(glyph, ICON_SMALL, palette.fg))
    }
}

/// A pill-shaped text button.
pub fn pill(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    active: bool,
    palette: &Palette,
) -> Stateful<Div> {
    let (bg, fg, hover) = if active {
        (
            palette.accent,
            palette.on_accent,
            palette.accent.alpha(0.88),
        )
    } else {
        (palette.bg3, palette.fg, palette.bg4)
    };
    div()
        .id(id)
        .h(px(PILL))
        .px(px(16.0))
        .flex_none()
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(crate::layout::font(TEXT_SMALL))
        .font_weight(WEIGHT_HEADING)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
}

/// A page title.
pub fn h1(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_size(crate::layout::font(TEXT_H1))
        .font_weight(WEIGHT_PAGE)
        .line_height(crate::layout::font(TEXT_H1 * 1.2))
        .child(text.into())
}

/// A section title.
pub fn h2(text: impl Into<SharedString>) -> impl IntoElement {
    div()
        .text_size(crate::layout::font(TEXT_H2))
        .font_weight(WEIGHT_HEADING)
        .line_height(crate::layout::font(TEXT_H2 * 1.3))
        .child(text.into())
}

/// A small caption in the tertiary color.
pub fn caption(text: impl Into<SharedString>, palette: &Palette) -> impl IntoElement {
    div()
        .text_size(crate::layout::font(TEXT_CAPTION))
        .text_color(palette.fg3)
        .child(text.into())
}

/// A centered message for an empty page.
pub fn empty(
    glyph: Icon,
    title: impl Into<SharedString>,
    detail: impl Into<SharedString>,
    palette: &Palette,
) -> Div {
    div()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .py(px(80.0))
        .px(px(20.0))
        .child(icon(glyph, 40.0, palette.fg3))
        .child(h2(title))
        .child(div().text_color(palette.fg2).child(detail.into()))
}

/// A compact select: a bordered button showing `label` that opens the menu `build` makes.
pub fn select_dropdown(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    pad_x: f32,
    palette: &Palette,
    _cx: &mut App,
    build: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
) -> AnyElement {
    let hover_bg = palette.bg4;
    div()
        .id(id)
        .role(Role::Button)
        .cursor_pointer()
        .flex()
        .items_center()
        .justify_center()
        .bg(palette.bg3)
        .text_color(palette.fg)
        .hover(move |style| style.bg(hover_bg))
        .active(move |style| style.bg(hover_bg))
        .border_1()
        .border_color(palette.line)
        .h(px(36.0))
        .px(px(pad_x))
        .rounded(px(RADIUS))
        .child(
            div()
                .flex()
                .items_center()
                .gap(px(6.0))
                .text_size(crate::layout::font(TEXT_SMALL))
                .child(label.into())
                .child(icon(Icon::CaretDown, 12.0, palette.fg2)),
        )
        .dropdown_menu(build)
        .into_any_element()
}

/// A switch, on when `on` is true, that calls `toggle` when clicked.
pub fn switch(
    id: &'static str,
    on: bool,
    palette: &Palette,
    toggle: impl Fn(&mut App) + 'static,
) -> AnyElement {
    div()
        .id(id)
        .flex_none()
        .w(px(40.0))
        .h(px(22.0))
        .p(px(3.0))
        .flex()
        .items_center()
        .rounded_full()
        .bg(if on { palette.accent } else { palette.bg4 })
        .when(on, |d| d.justify_end())
        .when(!on, |d| d.justify_start())
        .cursor_pointer()
        .child(div().size(px(16.0)).rounded_full().bg(if on {
            palette.on_accent
        } else {
            palette.fg2
        }))
        .on_click(move |_, _, cx| toggle(cx))
        .into_any_element()
}
