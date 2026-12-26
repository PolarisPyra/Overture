//! Covers, cards and round artist pictures.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use gpui::{
    AnyElement, App, ClickEvent, Div, ElementId, InteractiveElement as _, IntoElement, ObjectFit,
    ParentElement as _, RenderImage, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, div, img, prelude::FluentBuilder as _, px,
};

use crate::{
    assets::{Icon, icon},
    components::controls::WEIGHT_HEADING,
    covers::Artwork,
    theme::Palette,
    tokens::{ACTION, ICON, RADIUS_CARD, RADIUS_COVER, TEXT_SMALL},
};

/// Inner padding of a card around its cover.
const CARD_PADDING: f32 = 10.0;
/// Space between the cover of a card and its title.
const CARD_TITLE_GAP: f32 = 10.0;
/// Inset of the play button from the cover's corner.
const FAB_INSET: f32 = 8.0;
/// Artwork for a playlist or artist with a stable initial when the cover is missing.
pub(crate) fn tile(
    p: Palette,
    image: Option<Arc<gpui::RenderImage>>,
    name: &str,
    edge: f32,
) -> AnyElement {
    if image.is_some() {
        return cover_with(image, Icon::Album, edge, 9., &p);
    }
    div()
        .size(px(edge))
        .flex_none()
        .rounded(px(9.))
        .bg(p.bg4)
        .flex()
        .items_center()
        .justify_center()
        .text_size(px((edge * 0.4).round()))
        .font_weight(gpui::FontWeight::MEDIUM)
        .text_color(p.fg2)
        .child(
            name.chars()
                .next()
                .unwrap_or('?')
                .to_uppercase()
                .to_string(),
        )
        .into_any_element()
}

/// A square cover of edge `edge`, or a placeholder while it loads or when there is none.
pub fn cover(
    image: Option<Arc<RenderImage>>,
    edge: f32,
    radius: f32,
    palette: &Palette,
) -> AnyElement {
    cover_with(image, Icon::Album, edge, radius, palette)
}

/// Like [`cover`], with `placeholder` drawn when there is no image.
pub fn cover_with(
    image: Option<Arc<RenderImage>>,
    placeholder: Icon,
    edge: f32,
    radius: f32,
    palette: &Palette,
) -> AnyElement {
    match image {
        Some(image) => img(image)
            .size(px(edge))
            .flex_none()
            .rounded(px(radius))
            .object_fit(ObjectFit::Cover)
            .into_any_element(),
        None => div()
            .size(px(edge))
            .flex_none()
            .rounded(px(radius))
            .bg(palette.bg3)
            .flex()
            .items_center()
            .justify_center()
            .child(icon(
                placeholder,
                ((edge * 0.34).clamp(14.0, 48.0) / 4.0).round() * 4.0,
                palette.fg3,
            ))
            .into_any_element(),
    }
}

/// One quadrant tile of a 2×2 mosaic, rounding only its outer corner.
pub fn cover_quadrant(
    image: Option<Arc<RenderImage>>,
    edge: f32,
    quadrant: usize,
    radius: f32,
    palette: &Palette,
) -> AnyElement {
    let round = |el: Div| match quadrant {
        0 => el.rounded_tl(px(radius)),
        1 => el.rounded_tr(px(radius)),
        2 => el.rounded_bl(px(radius)),
        _ => el.rounded_br(px(radius)),
    };
    match image {
        Some(image) => {
            let tile = img(image)
                .size(px(edge))
                .flex_none()
                .object_fit(ObjectFit::Cover);
            match quadrant {
                0 => tile.rounded_tl(px(radius)).into_any_element(),
                1 => tile.rounded_tr(px(radius)).into_any_element(),
                2 => tile.rounded_bl(px(radius)).into_any_element(),
                _ => tile.rounded_br(px(radius)).into_any_element(),
            }
        }
        None => round(
            div()
                .size(px(edge))
                .flex_none()
                .bg(palette.bg3)
                .flex()
                .items_center()
                .justify_center()
                .child(icon(
                    Icon::Album,
                    ((edge * 0.34).clamp(14.0, 48.0) / 4.0).round() * 4.0,
                    palette.fg3,
                )),
        )
        .into_any_element(),
    }
}

/// A callback used by a card's actions.
pub type CardHandler = dyn Fn(&ClickEvent, &mut Window, &mut App);

/// What a card shows and does.
pub struct Card {
    /// Element id, unique among its siblings.
    pub id: ElementId,
    /// Cover image or loading state.
    pub artwork: Artwork,
    /// Icon shown while there is no image.
    pub placeholder: Icon,
    /// First line.
    pub title: SharedString,
    /// Second line.
    pub subtitle: SharedString,
    /// Outer width.
    pub width: f32,
    /// Whether the cover is a circle, for artists.
    pub round: bool,
    /// Whether this card is the one whose detail is open; it keeps the hover background.
    pub selected: bool,
    /// Opens what the card stands for.
    pub on_open: Box<CardHandler>,
    /// Plays it; cards without one show no play button.
    pub on_play: Option<Box<CardHandler>>,
}

impl std::fmt::Debug for Card {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Card")
            .field("id", &self.id)
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// Total height of a card of outer width `width`, for grid rows.
#[must_use]
pub fn card_height(width: f32, text: f32) -> f32 {
    width + CARD_TITLE_GAP + 2.0 * 20.0 * text / crate::tokens::TEXT
}

/// An album card placeholder with the same footprint as its loaded card.
pub fn card_skeleton(width: f32, palette: &Palette) -> AnyElement {
    let edge = width - 2.0 * CARD_PADDING;
    div()
        .w(px(width))
        .flex_none()
        .p(px(CARD_PADDING))
        .child(
            div()
                .size(px(edge))
                .rounded(px(RADIUS_COVER))
                .bg(palette.bg3),
        )
        .child(
            div()
                .mt(px(CARD_TITLE_GAP))
                .h(crate::layout::font(20.))
                .flex()
                .items_center()
                .child(div().w_3_4().h(px(10.0)).rounded_full().bg(palette.bg3)),
        )
        .child(
            div()
                .h(crate::layout::font(20.))
                .flex()
                .items_center()
                .child(div().w_1_2().h(px(8.0)).rounded_full().bg(palette.bg3)),
        )
        .into_any_element()
}

/// An album, artist or playlist card: cover, title and subtitle, and a play button on hover.
pub fn card(card: Card, palette: &Palette) -> Stateful<Div> {
    let Card {
        id,
        artwork,
        placeholder,
        title,
        subtitle,
        width,
        round,
        selected,
        on_open,
        on_play,
    } = card;
    let edge = width - 2.0 * CARD_PADDING;
    let radius = if round { edge / 2.0 } else { RADIUS_COVER };
    let hover = palette.bg3;
    let art = match artwork {
        Artwork::Loading => div()
            .size(px(edge))
            .rounded(px(radius))
            .bg(palette.bg3)
            .into_any_element(),
        Artwork::Missing => cover_with(None, placeholder, edge, radius, palette),
        Artwork::Ready(image) => cover_with(Some(image), placeholder, edge, radius, palette),
    };
    let group: SharedString = format!("card-{id:?}").into();
    let fab = on_play.map(|on_play| {
        let accent_hover = palette.accent.alpha(0.85);
        let fab_size = (edge * 0.25).clamp(26.0, 38.0).round();
        let fab_icon = ((fab_size * (ICON / ACTION)) / 2.0).round() * 2.0;
        let fab_inset = (edge * 0.06).clamp(5.0, FAB_INSET).round();
        div()
            .id("play")
            .absolute()
            .right(px(fab_inset))
            .bottom(px(fab_inset))
            .size(px(fab_size))
            .rounded_full()
            .bg(palette.accent)
            .flex()
            .items_center()
            .justify_center()
            .opacity(0.0)
            .group_hover(group.clone(), |style| style.opacity(1.0))
            .hover(move |style| style.bg(accent_hover))
            .on_click(move |event, window, cx| {
                cx.stop_propagation();
                on_play(event, window, cx);
            })
            .child(icon(Icon::Play, fab_icon, palette.on_accent))
    });
    // The selected card keeps the hover background, so it reads as held hover.
    let rest = selected.then_some(hover);
    div()
        .id(id)
        .group(group.clone())
        .w(px(width))
        .flex_none()
        .p(px(CARD_PADDING))
        .rounded(px(RADIUS_CARD))
        .cursor_pointer()
        .when_some(rest, |card, bg| card.bg(bg))
        .hover(move |style| style.bg(hover))
        .on_click(on_open)
        .child(div().relative().size(px(edge)).child(art).children(fab))
        .child(
            div()
                .mt(px(CARD_TITLE_GAP))
                .h(crate::layout::font(20.))
                .font_weight(WEIGHT_HEADING)
                .truncate()
                .when_round(round)
                .child(title),
        )
        .child(
            div()
                .h(crate::layout::font(20.))
                .text_size(crate::layout::font(TEXT_SMALL))
                .text_color(palette.fg2)
                .truncate()
                .when_round(round)
                .child(subtitle),
        )
}

/// Centers card text under round pictures.
trait CenterWhenRound {
    fn when_round(self, round: bool) -> Self;
}

impl CenterWhenRound for Div {
    fn when_round(self, round: bool) -> Self {
        if round { self.text_center() } else { self }
    }
}
