//! The Convert dialog: choose a format, quality and folder, then watch the batch run.
//!
//! The batch itself runs in the store (see [`Store::start_conversion`]), so the
//! dialog can be hidden and reopened while it runs and shows the same progress.

// Rust guideline compliant 2026-10-09

use std::path::{Path, PathBuf};

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, PathPromptOptions, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, WeakEntity, Window,
    component::{
        input::{InputEvent, InputState},
        menu::PopupMenuItem,
    },
    div, px, relative,
};
use overture_library::{
    TrackId,
    convert::{BIT_DEPTHS, Codec, PLACEHOLDERS, SAMPLE_RATES, check_pattern, target_paths},
};
use overture_system::settings::ConvertSettings;

use crate::{
    components::{
        controls::{select_dropdown, switch},
        dialog::{self, Tone, button, card, close, escape_closes, field},
    },
    store::{ConvertProgress, Store, conversion_summary, convert_options},
    theme::{Palette, palette},
    tokens::{RADIUS, TEXT_SMALL},
    views::page::segmented_pills,
};

/// Width of the Convert card, wide enough for the format choices in one row.
const WIDTH: f32 = 620.0;
/// Width of the label column of the settings.
const LABEL_WIDTH: f32 = 150.0;
/// Horizontal padding of the dropdowns.
const DROPDOWN_PAD: f32 = 12.0;
/// Height of the overall progress bar.
const BAR_HEIGHT: f32 = 8.0;
/// Height of the progress bar of one song.
const MINI_BAR_HEIGHT: f32 = 4.0;
/// Tallest the list of failures grows before it scrolls.
const FAILURES_HEIGHT: f32 = 160.0;
/// Hertz in a kilohertz, for sample rate labels.
const HZ_PER_KHZ: f32 = 1000.0;

/// Converts a set of songs to another format.
pub struct ConvertDialog {
    store: Entity<Store>,
    /// The local songs to convert; streamed ones were left out on opening.
    ids: Vec<TrackId>,
    /// How many of the chosen songs are streamed and cannot be converted.
    remote: usize,
    settings: ConvertSettings,
    pattern: Entity<InputState>,
    error: Option<SharedString>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl std::fmt::Debug for ConvertDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConvertDialog")
            .field("songs", &self.ids.len())
            .finish_non_exhaustive()
    }
}

impl ConvertDialog {
    /// Opens the dialog for `ids`, or the progress of the batch already running.
    pub fn open(store: &Entity<Store>, ids: &[TrackId], window: &mut Window, cx: &mut App) {
        store.update(cx, |store, cx| {
            if store.conversion().is_some() && !store.converting() {
                store.dismiss_conversion(cx);
            }
        });
        let dialog = cx.new(|cx| Self::new(store.clone(), ids, window, cx));
        dialog::open(dialog, cx);
    }

    fn new(
        store: Entity<Store>,
        ids: &[TrackId],
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let (local, remote, settings) = {
            let store = store.read(cx);
            let local: Vec<TrackId> = ids
                .iter()
                .copied()
                .filter(|&id| {
                    store
                        .library
                        .track(id)
                        .is_some_and(|track| !track.is_remote())
                })
                .collect();
            let remote = ids.len() - local.len();
            (local, remote, store.config.convert.clone())
        };
        let pattern = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("{album_artist}/{album}/{track} {title}")
                .default_value(settings.pattern.clone())
        });
        let subscriptions = vec![
            cx.observe(&store, |_, _, cx| cx.notify()),
            cx.subscribe_in(
                &pattern,
                window,
                |this, input, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => {
                        this.settings.pattern = input.read(cx).value().to_string();
                        this.error = None;
                        cx.notify();
                    }
                    InputEvent::PressEnter { .. } => this.start(window, cx),
                    _ => {}
                },
            ),
        ];
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        Self {
            store,
            ids: local,
            remote,
            settings,
            pattern,
            error: None,
            focus,
            _subscriptions: subscriptions,
        }
    }

    /// Starts the batch, or shows why it cannot start.
    fn start(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.ids.is_empty() || self.store.read(cx).converting() {
            return;
        }
        let settings = self.settings.clone();
        let ids = self.ids.clone();
        let result = self
            .store
            .update(cx, |store, cx| store.start_conversion(&ids, settings, cx));
        self.error = result.err().map(SharedString::from);
        cx.notify();
    }

    /// Asks for the output folder.
    fn choose_folder(&mut self, cx: &mut Context<Self>) {
        let prompt = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Choose folder".into()),
        });
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            if let Ok(Ok(Some(mut paths))) = prompt.await
                && let Some(folder) = paths.pop()
            {
                this.update(cx, |this, cx| {
                    this.settings.folder = Some(folder);
                    this.error = None;
                    cx.notify();
                })
                .ok();
            }
        })
        .detach();
    }

    /// Changes the format, keeping the quality when the new format offers it.
    fn set_codec(&mut self, codec: Codec, cx: &mut Context<Self>) {
        self.settings.codec = codec.id().to_owned();
        self.settings.quality = convert_options(&self.settings).quality.id();
        cx.notify();
    }

    /// Where the first song would be written, relative to the folder, or why the pattern fails.
    fn preview(&self, codec: Codec, cx: &App) -> Result<String, String> {
        check_pattern(&self.settings.pattern).map_err(|error| format!("File names: {error}."))?;
        let store = self.store.read(cx);
        let Some(track) = self.ids.first().and_then(|&id| store.library.track(id)) else {
            return Ok(String::new());
        };
        let folder = self
            .settings
            .folder
            .clone()
            .unwrap_or_else(|| PathBuf::from("/"));
        let paths = target_paths(&[track], &folder, &self.settings.pattern, codec)
            .map_err(|error| format!("File names: {error}."))?;
        Ok(paths
            .first()
            .map(|path| relative_to(path, &folder))
            .unwrap_or_default())
    }

    fn setup(&self, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let options = convert_options(&self.settings);
        let codec = options.codec;
        let this = cx.entity().downgrade();
        let codecs: Vec<(SharedString, Codec)> = Codec::ALL
            .iter()
            .map(|&codec| (SharedString::new_static(codec.label()), codec))
            .collect();
        let pick = this.clone();
        let formats = segmented_pills(
            "convert-codec",
            &codecs,
            codec,
            move |codec, cx| {
                pick.update(cx, |this, cx| this.set_codec(codec, cx)).ok();
            },
            palette,
        );

        let mut rows = div().flex().flex_col().gap(px(12.0));
        rows = rows.child(row("Format", formats.into_any_element(), palette));
        if codec.lossless() {
            let current = options.max_bits;
            let menu = this.clone();
            rows = rows.child(row(
                "Bit depth",
                select_dropdown(
                    "convert-bits",
                    bits_label(current),
                    DROPDOWN_PAD,
                    palette,
                    cx,
                    move |mut popup, _, _| {
                        for choice in
                            std::iter::once(None).chain(BIT_DEPTHS.iter().copied().map(Some))
                        {
                            let menu = menu.clone();
                            popup = popup.item(
                                PopupMenuItem::new(bits_label(choice))
                                    .checked(choice == current)
                                    .on_click(move |_, _, cx| {
                                        menu.update(cx, |this, cx| {
                                            this.settings.max_bits = choice;
                                            cx.notify();
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        popup
                    },
                ),
                palette,
            ));
        } else {
            let current = options.quality;
            let menu = this.clone();
            rows = rows.child(row(
                "Quality",
                select_dropdown(
                    "convert-quality",
                    codec.quality_label(current),
                    DROPDOWN_PAD,
                    palette,
                    cx,
                    move |mut popup, _, _| {
                        for &quality in codec.qualities() {
                            let menu = menu.clone();
                            popup = popup.item(
                                PopupMenuItem::new(codec.quality_label(quality))
                                    .checked(quality == current)
                                    .on_click(move |_, _, cx| {
                                        menu.update(cx, |this, cx| {
                                            this.settings.quality = quality.id();
                                            cx.notify();
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        popup
                    },
                ),
                palette,
            ));
        }
        if codec != Codec::Opus {
            let current = options.max_rate;
            let menu = this.clone();
            rows = rows.child(row(
                "Sample rate",
                select_dropdown(
                    "convert-rate",
                    rate_label(current),
                    DROPDOWN_PAD,
                    palette,
                    cx,
                    move |mut popup, _, _| {
                        for choice in
                            std::iter::once(None).chain(SAMPLE_RATES.iter().copied().map(Some))
                        {
                            let menu = menu.clone();
                            popup = popup.item(
                                PopupMenuItem::new(rate_label(choice))
                                    .checked(choice == current)
                                    .on_click(move |_, _, cx| {
                                        menu.update(cx, |this, cx| {
                                            this.settings.max_rate = choice;
                                            cx.notify();
                                        })
                                        .ok();
                                    }),
                            );
                        }
                        popup
                    },
                ),
                palette,
            ));
        }

        let folder_label: SharedString = self.settings.folder.as_ref().map_or_else(
            || SharedString::new_static("No folder chosen"),
            |folder| SharedString::from(folder.display().to_string()),
        );
        let chooser = this.clone();
        rows = rows.child(row(
            "Folder",
            div()
                .flex()
                .items_center()
                .gap(px(10.0))
                .min_w(px(0.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .truncate()
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .text_color(if self.settings.folder.is_some() {
                            palette.fg
                        } else {
                            palette.fg3
                        })
                        .child(folder_label),
                )
                .child(
                    button("convert-folder", "Choose\u{2026}", Tone::Quiet, palette).on_click(
                        move |_, _, cx| {
                            chooser.update(cx, |this, cx| this.choose_folder(cx)).ok();
                        },
                    ),
                )
                .into_any_element(),
            palette,
        ));

        let embed = this.clone();
        let overwrite = this;
        rows = rows
            .child(row(
                "Embed cover art",
                switch(
                    "convert-embed",
                    self.settings.embed_art,
                    palette,
                    move |cx| {
                        embed
                            .update(cx, |this, cx| {
                                this.settings.embed_art = !this.settings.embed_art;
                                cx.notify();
                            })
                            .ok();
                    },
                ),
                palette,
            ))
            .child(row(
                "Replace existing files",
                switch(
                    "convert-overwrite",
                    self.settings.overwrite,
                    palette,
                    move |cx| {
                        overwrite
                            .update(cx, |this, cx| {
                                this.settings.overwrite = !this.settings.overwrite;
                                cx.notify();
                            })
                            .ok();
                    },
                ),
                palette,
            ));

        let placeholders = PLACEHOLDERS
            .iter()
            .map(|(name, _)| format!("{{{name}}}"))
            .collect::<Vec<_>>()
            .join("  ");
        let preview = match self.preview(codec, cx) {
            Ok(path) if path.is_empty() => None,
            Ok(path) => Some((SharedString::from(format!("\u{2192} {path}")), palette.fg2)),
            Err(error) => Some((SharedString::from(error), palette.err)),
        };
        let naming = div()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .child(field("File names", &self.pattern, palette))
            .child(small(placeholders, palette.fg3))
            .children(preview.map(|(text, color)| small(text, color)));

        let mut notes = Vec::new();
        if self.remote > 0 {
            notes.push(small(
                match self.remote {
                    1 => "1 streamed song is left out; only files on this computer can be converted."
                        .to_owned(),
                    count => format!(
                        "{count} streamed songs are left out; only files on this computer can be converted."
                    ),
                },
                palette.fg3,
            ));
        }
        if let Some(error) = &self.error {
            notes.push(small(error.clone(), palette.err));
        }

        div()
            .flex()
            .flex_col()
            .gap(px(16.0))
            .child(rows)
            .child(naming)
            .children(notes)
            .into_any_element()
    }

    fn progress(progress: &ConvertProgress, palette: &Palette) -> AnyElement {
        let status = if progress.finished {
            conversion_summary(progress)
        } else {
            format!("{} of {} songs", progress.done(), progress.total)
        };
        let mut body = div()
            .flex()
            .flex_col()
            .gap(px(12.0))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap(px(12.0))
                    .text_size(crate::layout::font(TEXT_SMALL))
                    .child(div().text_color(palette.fg).child(status))
                    .child(
                        div()
                            .flex_none()
                            .text_color(palette.fg2)
                            .child(percent(progress.fraction())),
                    ),
            )
            .child(bar(progress.fraction(), BAR_HEIGHT, palette));
        if !progress.active.is_empty() {
            body = body.child(div().flex().flex_col().gap(px(8.0)).children(
                progress.active.iter().map(|(title, fraction)| {
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.0))
                        .child(small(title.clone(), palette.fg2).truncate())
                        .child(bar(*fraction, MINI_BAR_HEIGHT, palette))
                }),
            ));
        }
        if !progress.failed.is_empty() {
            body = body.child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .child(
                        small(format!("Failed ({})", progress.failed.len()), palette.err)
                            .font_weight(FontWeight::MEDIUM),
                    )
                    .child(
                        div()
                            .id("convert-failures")
                            .max_h(px(FAILURES_HEIGHT))
                            .overflow_y_scroll()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .children(progress.failed.iter().map(|(title, reason)| {
                                div()
                                    .flex()
                                    .flex_col()
                                    .child(small(title.clone(), palette.fg))
                                    .child(small(reason.clone(), palette.fg3))
                            })),
                    ),
            );
        }
        body.child(small(
            format!("To {}", progress.folder.display()),
            palette.fg3,
        ))
        .into_any_element()
    }
}

/// A setting: its label on the left, its control on the right.
fn row(label: &'static str, control: AnyElement, palette: &Palette) -> gpui::Div {
    div()
        .flex()
        .items_center()
        .gap(px(12.0))
        .child(
            div()
                .w(px(LABEL_WIDTH))
                .flex_none()
                .text_size(crate::layout::font(TEXT_SMALL))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.fg2)
                .child(label),
        )
        .child(div().flex_1().min_w(px(0.0)).flex().child(control))
}

/// A line of small text.
fn small(text: impl Into<SharedString>, color: gpui::Hsla) -> gpui::Div {
    div()
        .text_size(crate::layout::font(TEXT_SMALL))
        .text_color(color)
        .child(text.into())
}

/// A progress bar filled to `fraction`.
fn bar(fraction: f32, height: f32, palette: &Palette) -> gpui::Div {
    div()
        .w_full()
        .h(px(height))
        .rounded(px(RADIUS))
        .bg(palette.bg4)
        .child(
            div()
                .h_full()
                .w(relative(fraction.clamp(0.0, 1.0)))
                .rounded(px(RADIUS))
                .bg(palette.accent),
        )
}

/// `fraction` as a whole percentage.
fn percent(fraction: f32) -> String {
    format!("{:.0}%", (fraction.clamp(0.0, 1.0) * 100.0).floor())
}

/// The bit depth choice as the dropdown shows it.
fn bits_label(bits: Option<u8>) -> String {
    bits.map_or_else(
        || "Keep original".to_owned(),
        |bits| format!("At most {bits} bit"),
    )
}

/// The sample rate choice as the dropdown shows it.
fn rate_label(rate: Option<u32>) -> String {
    rate.map_or_else(
        || "Keep original".to_owned(),
        |rate| {
            #[expect(
                clippy::cast_precision_loss,
                reason = "sample rates are far below 2^24"
            )]
            let khz = rate as f32 / HZ_PER_KHZ;
            format!("At most {khz} kHz")
        },
    )
}

/// `path` inside `folder`, written relative to it.
fn relative_to(path: &Path, folder: &Path) -> String {
    path.strip_prefix(folder)
        .unwrap_or(path)
        .display()
        .to_string()
}

impl Render for ConvertDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let progress = self.store.read(cx).conversion().cloned();
        let (title, body, buttons) = if let Some(progress) = progress {
            let title = match (progress.finished, progress.cancelled) {
                (false, _) => "Converting",
                (true, false) => "Conversion finished",
                (true, true) => "Conversion stopped",
            };
            let buttons = if progress.finished {
                let folder = progress.folder.clone();
                let store = self.store.clone();
                vec![
                    button("convert-show", "Show files", Tone::Quiet, &palette)
                        .on_click(move |_, _, cx| cx.open_with_system(&folder))
                        .into_any_element(),
                    button("convert-done", "Done", Tone::Primary, &palette)
                        .on_click(move |_, _, cx| {
                            store.update(cx, |store, cx| store.dismiss_conversion(cx));
                            close(cx);
                        })
                        .into_any_element(),
                ]
            } else {
                let store = self.store.clone();
                vec![
                    button("convert-hide", "Hide", Tone::Quiet, &palette)
                        .on_click(|_, _, cx| close(cx))
                        .into_any_element(),
                    button("convert-stop", "Stop", Tone::Danger, &palette)
                        .on_click(move |_, _, cx| {
                            store.update(cx, |store, cx| store.cancel_conversion(cx));
                        })
                        .into_any_element(),
                ]
            };
            (
                title.to_owned(),
                Self::progress(&progress, &palette),
                buttons,
            )
        } else {
            let count = self.ids.len();
            let title = match count {
                1 => "Convert 1 song".to_owned(),
                count => format!("Convert {count} songs"),
            };
            let mut buttons = vec![
                button("convert-cancel", "Cancel", Tone::Quiet, &palette)
                    .on_click(|_, _, cx| close(cx))
                    .into_any_element(),
            ];
            if count > 0 {
                buttons.push(
                    button("convert-start", "Convert", Tone::Primary, &palette)
                        .on_click(cx.listener(|this, _, window, cx| this.start(window, cx)))
                        .into_any_element(),
                );
            }
            (title, self.setup(&palette, cx), buttons)
        };
        div()
            .track_focus(&self.focus)
            .on_key_down(escape_closes)
            .child(card(title, body, buttons, &palette).w(px(WIDTH)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels_name_the_limits() {
        assert_eq!(bits_label(None), "Keep original");
        assert_eq!(bits_label(Some(16)), "At most 16 bit");
        assert_eq!(rate_label(Some(44_100)), "At most 44.1 kHz");
        assert_eq!(rate_label(Some(48_000)), "At most 48 kHz");
        assert_eq!(percent(0.499), "49%");
        assert_eq!(percent(1.2), "100%");
    }

    #[test]
    fn previews_are_relative_to_the_folder() {
        assert_eq!(
            relative_to(Path::new("/out/A/B/01 C.mp3"), Path::new("/out")),
            "A/B/01 C.mp3"
        );
    }
}
