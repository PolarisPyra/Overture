//! The Properties dialog: everything known about one track and its file.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;

use gpui::{
    AppContext as _, Context, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px,
};
use overture_library::{Track, TrackId};

use crate::{
    components::{
        dialog::{self, Tone, button, card, close, escape_closes},
        rating,
        song_table::date,
        tracklist::duration,
    },
    store::Store,
    theme::palette,
    tokens::TEXT_SMALL,
};

/// Width of the Properties card, wider than other dialogs for long paths.
const WIDTH: f32 = 600.0;
/// Tallest the list of properties grows before it scrolls.
const LIST_HEIGHT: f32 = 440.0;
/// Width of the label column.
const LABEL_WIDTH: f32 = 140.0;
/// Bytes in a mebibyte, for file sizes.
const MIB: f64 = 1024.0 * 1024.0;

/// A read-only dialog listing a track's tags, format and file details.
pub struct PropertiesDialog {
    title: SharedString,
    rows: Vec<(SharedString, SharedString)>,
    path: Option<std::path::PathBuf>,
    focus: FocusHandle,
}

impl std::fmt::Debug for PropertiesDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PropertiesDialog")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl PropertiesDialog {
    /// Opens the properties of track `id`; does nothing for an unknown id.
    pub fn open(store: &gpui::Entity<Store>, id: TrackId, window: &mut Window, cx: &mut gpui::App) {
        let Some(track) = store.read(cx).library.track(id).cloned() else {
            return;
        };
        let dialog = cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Self {
                title: SharedString::from(Arc::clone(&track.title)),
                rows: rows(&track),
                path: (!track.is_remote()).then(|| track.path.clone()),
                focus,
            }
        });
        dialog::open(dialog, cx);
    }
}

/// The label and value of every property `track` has, skipping unknown ones.
fn rows(track: &Track) -> Vec<(SharedString, SharedString)> {
    let mut rows: Vec<(&'static str, String)> = Vec::new();
    let mut text = |label: &'static str, value: &str| {
        if !value.is_empty() {
            rows.push((label, value.to_owned()));
        }
    };
    text("Title", &track.title);
    text("Artist", &track.artist);
    text("Album", &track.album);
    text("Album artist", &track.album_artist);
    text("Composer", &track.composer);
    text("Genre", &track.genre);
    text("Disc subtitle", &track.disc_subtitle);
    text("Comment", &track.comment);
    let mut push = |label: &'static str, value: Option<String>| {
        if let Some(value) = value {
            rows.push((label, value));
        }
    };
    push("Year", track.year.map(|year| year.to_string()));
    push(
        "Track",
        track.track_no.map(|no| match track.disc_no {
            Some(disc) => format!("{no} (disc {disc})"),
            None => no.to_string(),
        }),
    );
    push("Length", Some(duration(track.duration).to_string()));
    push(
        "Rating",
        track.rating.map(|value| rating::label(value).to_string()),
    );
    push("BPM", track.bpm.map(|bpm| format!("{bpm:.0}")));
    push("Compilation", track.compilation.then(|| "Yes".to_owned()));
    let codec = track.extension().to_uppercase();
    push("Format", (!codec.is_empty()).then_some(codec));
    push(
        "Sample rate",
        track.sample_rate.map(|rate| format!("{rate} Hz")),
    );
    push(
        "Bit depth",
        track.bit_depth.map(|bits| format!("{bits} bit")),
    );
    push(
        "Bitrate",
        track.bitrate.map(|kbps| format!("{kbps} kbit/s")),
    );
    push("Channels", track.channels.map(channels));
    push("Track gain", track.gain_db.map(|db| format!("{db:+.2} dB")));
    push(
        "Track peak",
        track.track_peak.map(|peak| format!("{peak:.6}")),
    );
    push(
        "Album gain",
        track.album_gain_db.map(|db| format!("{db:+.2} dB")),
    );
    push(
        "Album peak",
        track.album_peak.map(|peak| format!("{peak:.6}")),
    );
    push(
        "Loudness",
        track.loudness.map(|lufs| format!("{lufs:.1} LUFS")),
    );
    push("Peak", track.peak.map(|peak| format!("{peak:.6}")));
    push(
        "Embedded lyrics",
        track.has_lyrics.then(|| "Yes".to_owned()),
    );
    push("Plays", Some(track.play_count.to_string()));
    push(
        "Skips",
        (track.skip_count > 0).then(|| track.skip_count.to_string()),
    );
    push(
        "Last played",
        track.last_played.map(|at| date(at).to_string()),
    );
    push(
        "Added",
        (track.added_at > 0).then(|| date(track.added_at).to_string()),
    );
    if track.is_cue_segment() {
        push(
            "CUE segment",
            Some(format!("#{} from {}", track.cue_no, duration(track.start))),
        );
    }
    push(
        "File size",
        (track.size > 0).then(|| {
            #[expect(clippy::cast_precision_loss, reason = "sizes are shown to one decimal")]
            let mib = track.size as f64 / MIB;
            format!("{mib:.1} MiB")
        }),
    );
    push(
        if track.is_remote() {
            "Location"
        } else {
            "Path"
        },
        Some(track.path.display().to_string()),
    );
    let brainz = &track.musicbrainz;
    for (label, id) in [
        ("MB recording", &brainz.recording),
        ("MB release", &brainz.release),
        ("MB release group", &brainz.release_group),
        ("MB artist", &brainz.artist),
    ] {
        push(label, id.as_deref().map(str::to_owned));
    }
    rows.into_iter()
        .map(|(label, value)| (SharedString::new_static(label), SharedString::from(value)))
        .collect()
}

/// Names common channel layouts, and counts the rest.
fn channels(count: u8) -> String {
    match count {
        1 => "Mono".to_owned(),
        2 => "Stereo".to_owned(),
        6 => "5.1".to_owned(),
        8 => "7.1".to_owned(),
        other => format!("{other} channels"),
    }
}

impl Render for PropertiesDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let list = div()
            .id("properties-list")
            .max_h(px(LIST_HEIGHT))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(6.0))
            .text_size(crate::layout::font(TEXT_SMALL))
            .children(self.rows.iter().map(|(label, value)| {
                div()
                    .flex()
                    .gap(px(12.0))
                    .child(
                        div()
                            .w(px(LABEL_WIDTH))
                            .flex_none()
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.fg2)
                            .child(label.clone()),
                    )
                    .child(div().flex_1().min_w(px(0.0)).child(value.clone()))
            }));
        let mut buttons = Vec::new();
        if let Some(path) = self.path.clone() {
            buttons.push(
                button(
                    "properties-reveal",
                    "Show in file manager",
                    Tone::Quiet,
                    &palette,
                )
                .on_click(move |_, _, cx| cx.reveal_path(&path))
                .into_any_element(),
            );
        }
        buttons.push(
            button("properties-close", "Close", Tone::Primary, &palette)
                .on_click(|_, _, cx| close(cx))
                .into_any_element(),
        );
        div()
            .track_focus(&self.focus)
            .on_key_down(escape_closes)
            .child(card(self.title.clone(), list, buttons, &palette).w(px(WIDTH)))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;

    #[test]
    fn rows_skip_unknown_properties_and_name_the_path() {
        let track = Track {
            title: Arc::from("Song"),
            path: PathBuf::from("/music/song.flac"),
            sample_rate: Some(44_100),
            channels: Some(2),
            ..Track::default()
        };
        let rows = rows(&track);
        let find = |label: &str| {
            rows.iter()
                .find(|(name, _)| name.as_ref() == label)
                .map(|(_, value)| value.to_string())
        };
        assert_eq!(find("Title").as_deref(), Some("Song"));
        assert_eq!(find("Channels").as_deref(), Some("Stereo"));
        assert_eq!(find("Path").as_deref(), Some("/music/song.flac"));
        assert_eq!(find("Artist"), None);
        assert_eq!(find("Bit depth"), None);
    }
}
