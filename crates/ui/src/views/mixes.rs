//! Mix cards for Home and the cover mosaics of track collections.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use gpui::{
    AnyElement, App, AppContext as _, Entity, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    px,
};
use overture_library::{Library, mixes::Mix};

use crate::{
    assets::{Icon, icon},
    components::artwork::{cover_quadrant, cover_with},
    covers::{Quality, album_cover},
    store::{Store, now},
    theme::{Palette, palette},
    tokens::{RADIUS_COVER, TEXT_CAPTION},
};

/// How many mixes Home offers.
const MIX_COUNT: usize = 6;
/// Width of a mix card.
const MIX_CARD: f32 = 168.0;
/// Seconds in a day.
const DAY: i64 = 86_400;

/// Up to four different album covers of `tracks` in a square of edge `edge`.
///
/// Fewer than four albums show the first cover whole; no tracks show `placeholder`.
pub fn mosaic(
    library: &Library,
    tracks: impl IntoIterator<Item = usize>,
    placeholder: Icon,
    edge: f32,
    radius: f32,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let albums = distinct_albums(library, tracks, 4);
    if albums.len() < 4 {
        let image = albums
            .first()
            .and_then(|&album| album_cover(library, album, quality(edge), window, cx));
        return cover_with(image, placeholder, edge, radius, palette);
    }
    let half = edge / 2.0;
    let tiles: Vec<AnyElement> = albums
        .iter()
        .enumerate()
        .map(|(quadrant, &album)| {
            let image = album_cover(library, album, quality(half), window, cx);
            cover_quadrant(image, half, quadrant, radius, palette)
        })
        .collect();
    div()
        .size(px(edge))
        .flex_none()
        .flex()
        .flex_wrap()
        .overflow_hidden()
        .rounded(px(radius))
        .children(tiles)
        .into_any_element()
}

/// The cover quality for a tile of `edge` logical pixels.
fn quality(edge: f32) -> Quality {
    if edge <= 48.0 {
        Quality::Thumb
    } else {
        Quality::Card
    }
}

/// Up to `limit` different albums of `tracks`, in order of first appearance.
fn distinct_albums(
    library: &Library,
    tracks: impl IntoIterator<Item = usize>,
    limit: usize,
) -> Vec<usize> {
    let mut albums = Vec::with_capacity(limit);
    for track in tracks {
        if let Some(album) = library.album_of.get(track)
            && !albums.contains(&album.0)
        {
            albums.push(album.0);
            if albums.len() == limit {
                break;
            }
        }
    }
    albums
}

/// Today's mixes, computed once per day and library revision.
struct MixCache {
    key: (u64, i64),
    mixes: Arc<[Mix]>,
}

/// Mix cards for Home, or `None` when the library cannot make any.
pub fn shelf(store: &Entity<Store>, window: &mut Window, cx: &mut App) -> Option<Vec<AnyElement>> {
    let cache = window.use_keyed_state("home-mixes", cx, |_, _| MixCache {
        key: (0, -1),
        mixes: Arc::from([]),
    });
    let state = store.read(cx);
    let key = (state.revision, now().div_euclid(DAY));
    let library = Arc::clone(&state.library);
    if cache.read(cx).key != key && !state.loading_library {
        let mixes: Arc<[Mix]> = state.daily_mixes(MIX_COUNT).into();
        cache.update(cx, |cache, _| {
            cache.key = key;
            cache.mixes = mixes;
        });
    }
    let mixes = Arc::clone(&cache.read(cx).mixes);
    if mixes.is_empty() {
        return None;
    }
    let palette = palette(cx);
    Some(
        mixes
            .iter()
            .enumerate()
            .map(|(position, mix)| mix_card(position, mix, &library, store, &palette, window, cx))
            .collect(),
    )
}

/// One mix: a cover mosaic, its name and what it is built from; a click plays it.
fn mix_card(
    position: usize,
    mix: &Mix,
    library: &Library,
    store: &Entity<Store>,
    palette: &Palette,
    window: &mut Window,
    cx: &mut App,
) -> AnyElement {
    let indices: Vec<usize> = mix
        .tracks
        .iter()
        .filter_map(|&id| library.index_of(id))
        .collect();
    let art = mosaic(
        library,
        indices,
        Icon::Mix,
        MIX_CARD,
        RADIUS_COVER,
        palette,
        window,
        cx,
    );
    let subtitle: SharedString = if mix.artists.is_empty() {
        format!("{} songs", mix.tracks.len()).into()
    } else {
        mix.artists
            .iter()
            .take(3)
            .map(AsRef::as_ref)
            .collect::<Vec<&str>>()
            .join(", ")
            .into()
    };
    let tracks = mix.tracks.clone();
    let play = store.clone();
    let group: SharedString = format!("home-mix-{position}").into();
    div()
        .id(gpui::ElementId::NamedInteger(
            "home-mix".into(),
            position as u64,
        ))
        .w(px(MIX_CARD))
        .flex_none()
        .group(group.clone())
        .cursor_pointer()
        .on_click(move |_, _, cx| play.update(cx, |store, cx| store.play_ids(&tracks, cx)))
        .child(
            div().relative().size(px(MIX_CARD)).child(art).child(
                div()
                    .absolute()
                    .right(px(8.0))
                    .bottom(px(8.0))
                    .size(px(38.0))
                    .rounded_full()
                    .bg(palette.accent)
                    .flex()
                    .items_center()
                    .justify_center()
                    .opacity(0.0)
                    .group_hover(group, |style| style.opacity(1.0))
                    .child(icon(Icon::Play, 18.0, palette.on_accent)),
            ),
        )
        .child(
            div()
                .mt(px(8.0))
                .h(px(20.0))
                .truncate()
                .font_weight(FontWeight::SEMIBOLD)
                .child(SharedString::from(mix.name.clone())),
        )
        .child(
            div()
                .h(px(20.0))
                .truncate()
                .text_size(crate::layout::font(TEXT_CAPTION))
                .text_color(palette.fg2)
                .child(subtitle),
        )
        .into_any_element()
}

/// Starts creating the selection-independent entity type, for `cx.new` type inference.
#[doc(hidden)]
pub fn _unused(cx: &mut App) -> Entity<()> {
    cx.new(|_| ())
}
