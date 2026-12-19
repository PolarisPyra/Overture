//! The search syntax dialog: every filter the search field understands.

// Rust guideline compliant 2026-10-09

use gpui::{
    AppContext as _, Context, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, StatefulInteractiveElement as _, Styled as _, Window, div, px,
};

use crate::{
    components::dialog::{self, Tone, button, card, close, escape_closes},
    theme::palette,
    tokens::TEXT_SMALL,
};

/// Width of the help card, wide enough for the examples on one line.
const WIDTH: f32 = 620.0;
/// Tallest the list grows before it scrolls.
const LIST_HEIGHT: f32 = 460.0;
/// Width of the example column.
const EXAMPLE_WIDTH: f32 = 230.0;

/// Groups of `(example, meaning)` rows, each under a heading.
const SECTIONS: &[(&str, &[(&str, &str)])] = &[
    (
        "Words",
        &[
            ("halo", "Title, artist, album or composer contains “halo”"),
            ("beyonce", "Accents and case are ignored: finds “Beyoncé”"),
            ("\"hard rock\"", "Quotes keep words together"),
        ],
    ),
    (
        "Text fields",
        &[
            ("artist:queen", "Artist contains “queen”"),
            ("artist:=queen", "Artist is exactly “queen”"),
            ("-genre:pop", "Leave out what matches"),
            (
                "album: albumartist: title: genre: composer: comment: path: folder: format: provider:",
                "Other text fields",
            ),
        ],
    ),
    (
        "Numbers",
        &[
            ("year:1999", "Equal to"),
            ("rating:>=8", "Ratings are in half stars, 0 to 10"),
            ("plays:<3", "Less than; > is more than"),
            ("year:1990..1999", "Within an inclusive range"),
            (
                "skips: bpm: bitrate: samplerate: bitdepth: duration: track: disc:",
                "Other number fields; duration is in seconds",
            ),
        ],
    ),
    (
        "Dates",
        &[
            ("added:<30d", "Added within the last 30 days"),
            ("played:>6m", "Last played more than 6 months ago"),
            ("added:2024", "During 2024; also 2024-05 or 2024-05-01"),
            (
                "added:>=2024-05",
                "From May 2024 on; <= up to the end of it",
            ),
            (
                "played:2020..2022",
                "From the start of 2020 to the end of 2022",
            ),
            ("-played:<1y", "Not played in the last year, or never"),
            (
                "d  w  m  y",
                "Days, weeks, months of 30 days, years of 365 days",
            ),
        ],
    ),
    (
        "Yes or no",
        &[
            ("favorite:yes", "Liked songs; also lyrics: and compilation:"),
            ("favorite:no", "Everything else"),
        ],
    ),
];

/// A read-only dialog listing the search syntax.
#[derive(Debug)]
pub struct SearchHelp {
    focus: FocusHandle,
}

impl SearchHelp {
    /// Opens the search syntax help.
    pub fn open(window: &mut Window, cx: &mut gpui::App) {
        let dialog = cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Self { focus }
        });
        dialog::open(dialog, cx);
    }
}

impl Render for SearchHelp {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let list = div()
            .id("search-help-list")
            .max_h(px(LIST_HEIGHT))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .text_size(crate::layout::font(TEXT_SMALL))
            .children(SECTIONS.iter().map(|(heading, rows)| {
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.fg2)
                            .child(*heading),
                    )
                    .children(rows.iter().map(|(example, meaning)| {
                        div()
                            .flex()
                            .gap(px(12.0))
                            .child(
                                div()
                                    .w(px(EXAMPLE_WIDTH))
                                    .flex_none()
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(palette.accent)
                                    .child(*example),
                            )
                            .child(div().flex_1().min_w(px(0.0)).child(*meaning))
                    }))
            }))
            .child(
                div()
                    .text_color(palette.fg2)
                    .child("Combine any of these: every word and filter must match."),
            );
        div()
            .track_focus(&self.focus)
            .on_key_down(escape_closes)
            .child(
                card(
                    "Search syntax",
                    list,
                    vec![
                        button("search-help-close", "Close", Tone::Primary, &palette)
                            .on_click(|_, _, cx| close(cx))
                            .into_any_element(),
                    ],
                    &palette,
                )
                .w(px(WIDTH)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_example_filter_parses() {
        let library = overture_library::Library::new(Vec::new());
        for (_, rows) in SECTIONS {
            for (example, _) in *rows {
                // Field lists and unit legends are not queries.
                if example.contains(": ") || example.contains("  ") {
                    continue;
                }
                assert!(
                    overture_library::query_definition(example).is_some(),
                    "{example} is a query"
                );
                let _ = overture_library::search(&library, example);
            }
        }
    }
}
