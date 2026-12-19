//! The Library extras and the Offline & cache, Play on and Device sync panes.

// Rust guideline compliant 2026-10-09

use gpui::{AnyElement, App, ElementId, PathPromptOptions, SharedString};
use overture_library::convert::Codec;
use overture_system::{
    Config,
    settings::{AlbumGrouping, TranscodeFormat},
};

use super::{Kit, prompt_path};
use crate::{
    assets::Icon,
    components::{controls::switch, convert_dialog::ConvertDialog},
    store::{conversion_summary, convert_options},
};

/// Lowest port the remote control may listen on; the ones below need privileges.
const LOWEST_PORT: u16 = 1024;

/// The Library rows about how the library is arranged.
pub(crate) fn library_rows(kit: &Kit<'_>, config: &Config, cx: &mut App) -> Vec<AnyElement> {
    let library = &config.library;
    let grouping = kit.choice(
        "album-grouping",
        &[
            (AlbumGrouping::Split, "Kept apart by album artist"),
            (AlbumGrouping::Merge, "Merged into one album"),
        ],
        &library.album_grouping,
        "Kept apart by album artist",
        |config, grouping| config.library.album_grouping = grouping,
        cx,
    );
    let articles = kit.toggle("ignore-articles", library.ignore_articles, |config| {
        config.library.ignore_articles = !config.library.ignore_articles;
    });
    let shortest = kit.choice(
        "hide-short-tracks",
        &[
            (0_u32, "Show everything"),
            (10, "Shorter than 10 seconds"),
            (30, "Shorter than 30 seconds"),
            (60, "Shorter than a minute"),
        ],
        &library.hide_shorter_than_secs,
        format!("Shorter than {} seconds", library.hide_shorter_than_secs),
        |config, secs| config.library.hide_shorter_than_secs = secs,
        cx,
    );
    vec![
        kit.group("Organization"),
        kit.row(
            "Albums with the same title",
            Some("Whether two albums that share a title but not an album artist are one album."),
            grouping,
        ),
        kit.row(
            "Ignore \"The\", \"A\" and \"An\" when sorting",
            Some("Sorts The Beatles under B."),
            articles,
        ),
        kit.row(
            "Hide short tracks",
            Some("Keeps skits, jingles and sound effects out of the library."),
            shortest,
        ),
    ]
}

/// `bytes` as "12.3 MB", in the largest unit that keeps it above one.
fn size_label(bytes: u64) -> String {
    const UNITS: [(&str, u64); 3] = [("GB", 1 << 30), ("MB", 1 << 20), ("KB", 1 << 10)];
    UNITS
        .into_iter()
        .find(|(_, unit)| bytes >= *unit)
        .map_or_else(
            || format!("{bytes} bytes"),
            |(name, unit)| {
                let tenths = bytes * 10 / unit;
                format!("{}.{} {name}", tenths / 10, tenths % 10)
            },
        )
}

/// The Offline & cache pane: what Overture keeps on disk besides the music.
pub(crate) fn offline(kit: &Kit<'_>, cx: &App) -> AnyElement {
    let state = kit.store.read(cx);
    let caches = state.cache_usage();
    let total: u64 = caches.iter().map(|cache| cache.bytes).sum();
    let refresh_store = kit.store.clone();
    let refresh = kit.button(
        "cache-refresh",
        "Measure again",
        Some(Icon::Sync),
        true,
        move |_, cx| {
            refresh_store.update(cx, |store, cx| store.refresh_cache_usage(cx));
        },
    );
    let mut rows = vec![
        kit.note(
            "Overture plays the files in your music folders, so nothing needs downloading. \
             These are the files it keeps to open faster; emptying one never touches your music.",
        ),
        kit.row(
            "Space used",
            None,
            kit.cluster(vec![
                gpui::IntoElement::into_any_element(size_label(total)),
                refresh,
            ]),
        ),
    ];
    rows.extend(caches.iter().enumerate().map(|(index, cache)| {
        let clear_store = kit.store.clone();
        let folder = cache.folder.clone();
        let clear = kit.button(
            ElementId::NamedInteger("cache-clear".into(), index as u64),
            "Empty",
            Some(Icon::Trash),
            cache.files > 0,
            move |_, cx| clear_store.update(cx, |store, cx| store.clear_cache(&folder, cx)),
        );
        let hint = format!(
            "{}, {} files. {}",
            size_label(cache.bytes),
            cache.files,
            cache.note
        );
        kit.row(cache.label, Some(&hint), clear)
    }));
    kit.pane("Offline & cache", rows)
}

/// The Play on pane: network speakers and the remote control.
pub(crate) fn play_on(kit: &Kit<'_>, config: &Config, cx: &mut App) -> AnyElement {
    let state = kit.store.read(cx);
    let targets = state.cast_targets();
    let active = state.cast_active();
    let searching = state.is_discovering_cast_targets();
    let address = state.api_address();
    let search_store = kit.store.clone();
    let search = kit.button(
        "cast-search",
        if searching {
            "Search again"
        } else {
            "Search the network"
        },
        Some(Icon::Search),
        true,
        move |_, cx| search_store.update(cx, |store, cx| store.discover_cast_targets(cx)),
    );
    let mut rows = vec![kit.row(
        "Speakers and TVs",
        Some("Chromecast, Sonos and UPnP devices on your network."),
        search,
    )];
    if searching && targets.is_empty() {
        rows.push(kit.note("No devices found yet."));
    }
    rows.extend(targets.into_iter().enumerate().map(|(index, target)| {
        let playing = active
            .as_ref()
            .filter(|(current, _)| current.id == target.id);
        let label = match playing {
            Some((_, true)) => "Connecting...",
            Some((_, false)) => "Disconnect",
            None => "Play here",
        };
        let connect_store = kit.store.clone();
        let wanted = playing.is_none().then(|| target.id.clone());
        let connect = kit.button(
            ElementId::NamedInteger("cast-target".into(), index as u64),
            label,
            Some(Icon::Cast),
            true,
            move |_, cx| {
                let wanted = wanted.clone();
                connect_store.update(cx, |store, cx| store.cast_to(wanted, cx));
            },
        );
        kit.row(target.name, Some(target.kind.as_ref()), connect)
    }));
    let reconnect = kit.toggle("cast-reconnect", config.cast.reconnect_on_start, |config| {
        config.cast.reconnect_on_start = !config.cast.reconnect_on_start;
    });
    let transcode = kit.toggle("cast-transcode", config.cast.transcode, |config| {
        config.cast.transcode = !config.cast.transcode;
    });
    let lossless = config.cast.transcode_settings.format == TranscodeFormat::Flac;
    let format = kit.choice(
        "cast-format",
        &[(false, "MP3"), (true, "FLAC (lossless)")],
        &lossless,
        "MP3",
        |config, lossless| {
            config.cast.transcode_settings.format = if lossless {
                TranscodeFormat::Flac
            } else {
                TranscodeFormat::Mp3
            };
        },
        cx,
    );
    rows.extend([
        kit.row(
            "Reconnect when Overture starts",
            Some("Goes back to the device that was playing when Overture closed."),
            reconnect,
        ),
        kit.row(
            "Convert what a device cannot play",
            Some("Off sends every file as it is, which some devices refuse."),
            transcode,
        ),
        kit.row("Convert to", None, format),
        kit.group("Remote control"),
    ]);
    let enabled = config.api.enabled;
    let api_store = kit.store.clone();
    let api_switch = switch("api-enabled-toggle", enabled, kit.palette, move |cx| {
        api_store.update(cx, |store, cx| store.set_api_enabled(!enabled, cx));
    });
    let port = config.api.port;
    let port_store = kit.store.clone();
    let port_control = kit.nudge("api-port", port.to_string(), move |direction, cx| {
        let next = if direction > 0.0 {
            port.saturating_add(1)
        } else {
            port.saturating_sub(1).max(LOWEST_PORT)
        };
        port_store.update(cx, |store, cx| store.set_api_port(next, cx));
    });
    let status = match address {
        Some(address) => format!("Listening on http://{address}"),
        None if enabled => "Not running; the port may be taken.".to_owned(),
        None => "Lets scripts and other apps on this computer control playback.".to_owned(),
    };
    rows.extend([
        kit.row("Local control API", Some(&status), api_switch),
        kit.row(
            "Port",
            Some("Only reachable from this computer."),
            port_control,
        ),
    ]);
    kit.pane("Play on", rows)
}

/// The Device sync pane: converting the library for a player or phone.
pub(crate) fn device_sync(kit: &Kit<'_>, config: &Config, cx: &mut App) -> AnyElement {
    let convert = &config.convert;
    let options = convert_options(convert);
    let codec = options.codec;
    let codecs: Vec<(String, SharedString)> = Codec::ALL
        .into_iter()
        .map(|codec| (codec.id().to_owned(), codec.label().into()))
        .collect();
    let codec_store = kit.store.clone();
    let codec_menu = kit.pick(
        "sync-codec",
        codecs,
        Some(&codec.id().to_owned()),
        codec.label(),
        move |id, cx| {
            codec_store.update(cx, |store, cx| {
                store.change_settings(
                    |config| {
                        config.convert.codec = id;
                        // A quality the new format lacks falls back to its default.
                        config.convert.quality = convert_options(&config.convert).quality.id();
                    },
                    cx,
                );
            });
        },
        cx,
    );
    let qualities: Vec<(String, SharedString)> = codec
        .qualities()
        .iter()
        .map(|quality| (quality.id(), codec.quality_label(*quality).into()))
        .collect();
    let quality_store = kit.store.clone();
    let quality_menu = kit.pick(
        "sync-quality",
        qualities,
        Some(&options.quality.id()),
        codec.quality_label(options.quality),
        move |id, cx| {
            quality_store.update(cx, |store, cx| {
                store.change_settings(|config| config.convert.quality = id, cx);
            });
        },
        cx,
    );
    let choose_store = kit.store.clone();
    let choose = kit.button(
        "sync-folder",
        "Choose",
        Some(Icon::Folder),
        true,
        move |_, cx| {
            prompt_path(
                &choose_store,
                PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some("Choose the device or folder to fill".into()),
                },
                cx,
                |store, path, cx| {
                    store.change_settings(|config| config.convert.folder = Some(path), cx);
                },
            );
        },
    );
    let folder_hint = convert.folder.as_ref().map_or_else(
        || "The device, memory card or folder the converted music goes to.".to_owned(),
        |folder| folder.display().to_string(),
    );
    let pattern = kit.choice(
        "sync-pattern",
        &[
            (
                "{album_artist}/{album}/{track} {title}".to_owned(),
                "Artist / Album / 01 Title",
            ),
            (
                "{album_artist} - {album}/{track} {title}".to_owned(),
                "Artist - Album / 01 Title",
            ),
            ("{album}/{track} {title}".to_owned(), "Album / 01 Title"),
            (
                "{artist} - {title}".to_owned(),
                "Artist - Title, one folder",
            ),
            ("{filename}".to_owned(), "Original names, one folder"),
        ],
        &convert.pattern,
        convert.pattern.clone(),
        |config, pattern| config.convert.pattern = pattern,
        cx,
    );
    let max_rate = kit.choice(
        "sync-max-rate",
        &[
            (None, "Keep the source rate"),
            (Some(44_100_u32), "44.1 kHz"),
            (Some(48_000), "48 kHz"),
            (Some(96_000), "96 kHz"),
        ],
        &convert.max_rate,
        convert
            .max_rate
            .map_or_else(String::new, |rate| format!("{rate} Hz")),
        |config, rate| config.convert.max_rate = rate,
        cx,
    );
    let max_bits = kit.choice(
        "sync-max-bits",
        &[
            (None, "Keep the source depth"),
            (Some(16_u8), "16 bit"),
            (Some(24), "24 bit"),
        ],
        &convert.max_bits,
        convert
            .max_bits
            .map_or_else(String::new, |bits| format!("{bits} bit")),
        |config, bits| config.convert.max_bits = bits,
        cx,
    );
    let art = kit.toggle("sync-embed-art", convert.embed_art, |config| {
        config.convert.embed_art = !config.convert.embed_art;
    });
    let overwrite = kit.toggle("sync-overwrite", convert.overwrite, |config| {
        config.convert.overwrite = !config.convert.overwrite;
    });
    let state = kit.store.read(cx);
    let converting = state.converting();
    let progress = state.conversion().map(conversion_summary);
    let start_store = kit.store.clone();
    let start = kit.button(
        "sync-start",
        "Convert the whole library",
        Some(Icon::Waveform),
        !converting,
        move |window, cx| {
            let ids: Vec<_> = start_store
                .read(cx)
                .library
                .tracks
                .iter()
                .map(|track| track.id)
                .collect();
            ConvertDialog::open(&start_store, &ids, window, cx);
        },
    );
    let cancel_store = kit.store.clone();
    let cancel = kit.button(
        "sync-cancel",
        "Stop",
        Some(Icon::Close),
        converting,
        move |_, cx| {
            cancel_store.update(cx, |store, cx| store.cancel_conversion(cx));
        },
    );
    kit.pane(
        "Device sync",
        vec![
            kit.note(
                "Fills a player, phone or memory card with a converted copy of your music. \
                 Files already there are skipped, so running it again only adds what is new. \
                 To send single albums or songs, use Convert in their menus.",
            ),
            kit.row("Destination", Some(&folder_hint), choose),
            kit.row("Format", None, codec_menu),
            kit.row("Quality", None, quality_menu),
            kit.row("Folders and file names", None, pattern),
            kit.row(
                "Highest sample rate",
                Some("Faster files are resampled for players that cannot handle them."),
                max_rate,
            ),
            kit.row(
                "Highest bit depth",
                Some("Applies to lossless formats."),
                max_bits,
            ),
            kit.row("Embed cover art", None, art),
            kit.row(
                "Replace existing files",
                Some("Off skips what the destination already has."),
                overwrite,
            ),
            kit.row(
                "Sync",
                progress.as_deref(),
                kit.cluster(vec![start, cancel]),
            ),
        ],
    )
}
