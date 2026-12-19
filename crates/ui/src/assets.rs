//! What the binary carries inside it: the Phosphor icons and the Allo typeface.

// Rust guideline compliant 2026-10-09

use std::borrow::Cow;

use gpui::{App, AssetSource, Hsla, SharedString, Styled as _, Svg, px, svg};

/// Declares [`Icon`] and the embedded SVG of each variant.
macro_rules! icons {
    ($($name:ident => $file:literal,)*) => {
        /// An icon of the interface, drawn in the color of the text around it.
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum Icon {
            $(
                #[doc = concat!("`assets/icons/", $file, ".svg`.")]
                $name,
            )*
        }

        impl Icon {
            /// Uses the embedded Phosphor artwork in a popup menu.
            pub(crate) fn menu_icon(self) -> gpui::component::Icon {
                let outline = if self == Self::Play { Self::PlayLine } else { self };
                gpui::component::Icon::empty()
                    .path(format!("menu/{}", outline.path()))
            }

            /// The asset path GPUI loads it from.
            #[must_use]
            pub fn path(self) -> &'static str {
                match self {
                    $(Self::$name => concat!("icons/", $file, ".svg"),)*
                }
            }
        }

        /// Asset path and SVG bytes of every icon.
        const ICON_FILES: &[(&str, &[u8])] = &[
            $((concat!("icons/", $file, ".svg"), include_bytes!(concat!("../../../assets/icons/", $file, ".svg"))),)*
        ];
    };
}

icons! {
    Album => "album",
    Artist => "artist",
    Back => "back",
    CaretDown => "caret-down",
    CaretUp => "caret-up",
    Discs => "discs",
    Cast => "cast",
    Check => "check",
    Close => "close",
    Folder => "folder",
    Forward => "fwd",
    HeartOutline => "heart-outline",
    Heart => "heart",
    Home => "home",
    Logo => "logo",
    Lyrics => "lyrics",
    Mini => "mini",
    More => "more",
    Mute => "mute",
    Next => "next",
    PauseLine => "pause-line",
    Pause => "pause",
    PlayLine => "play-line",
    Playlist => "playlist",
    Play => "play",
    Plus => "plus",
    Prev => "prev",
    Queue => "queue",
    RepeatOne => "repeat-one",
    Repeat => "repeat",
    Search => "search",
    SortAscending => "sort-ascending",
    SortDescending => "sort-descending",
    Settings => "settings",
    Shuffle => "shuffle",
    Song => "song",
    Sync => "sync",
    Waveform => "waveform",
    VolumeLow => "volume-low",
    Volume => "volume",
    Star => "star",
    StarOutline => "star-outline",
    StarHalf => "star-half",
    Smart => "smart",
    Genre => "genre",
    Composer => "composer",
    Calendar => "calendar",
    Stats => "stats",
    Trash => "trash",
    Pencil => "pencil",
    Copy => "copy",
    Export => "export",
    Import => "import",
    Question => "question",
    CaretRight => "caret-right",
    Grip => "grip",
    Fire => "fire",
    Clock => "clock",
    Mix => "mix",
    FolderOpen => "folder-open",
    MusicNotes => "music-notes",
    AbLoop => "ab-loop",
}

/// Asset path and bytes of one kit override in `assets/icons/kit`.
macro_rules! kit_icon {
    ($file:literal) => {
        (
            concat!("icons/", $file, ".svg"),
            include_bytes!(concat!("../../../assets/icons/kit/", $file, ".svg")),
        )
    };
}

/// Phosphor replacements for the UI kit's Lucide icons, under the kit's paths.
///
/// The kit draws these itself (window buttons, menu carets, input clear
/// buttons); serving them first keeps every icon in the window Phosphor.
const KIT_ICON_FILES: &[(&str, &[u8])] = &[
    kit_icon!("arrow-down"),
    kit_icon!("arrow-left"),
    kit_icon!("arrow-right"),
    kit_icon!("arrow-up"),
    kit_icon!("asterisk"),
    kit_icon!("ban"),
    kit_icon!("bell"),
    kit_icon!("book-open"),
    kit_icon!("chevron-down"),
    kit_icon!("chevron-left"),
    kit_icon!("chevron-right"),
    kit_icon!("chevron-up"),
    kit_icon!("chevrons-up-down"),
    kit_icon!("circle-alert"),
    kit_icon!("circle-check"),
    kit_icon!("circle-user"),
    kit_icon!("circle-x"),
    kit_icon!("dash"),
    kit_icon!("delete"),
    kit_icon!("ellipsis"),
    kit_icon!("ellipsis-vertical"),
    kit_icon!("external-link"),
    kit_icon!("eye"),
    kit_icon!("eye-off"),
    kit_icon!("file"),
    kit_icon!("file-text"),
    kit_icon!("globe"),
    kit_icon!("heart-off"),
    kit_icon!("inbox"),
    kit_icon!("info"),
    kit_icon!("loader"),
    kit_icon!("loader-circle"),
    kit_icon!("maximize"),
    kit_icon!("menu"),
    kit_icon!("mic"),
    kit_icon!("minimize"),
    kit_icon!("minus"),
    kit_icon!("panel-left"),
    kit_icon!("panel-right"),
    kit_icon!("redo"),
    kit_icon!("redo-2"),
    kit_icon!("refresh-cw"),
    kit_icon!("replace"),
    kit_icon!("rotate-cw"),
    kit_icon!("square"),
    kit_icon!("star-off"),
    kit_icon!("triangle-alert"),
    kit_icon!("undo"),
    kit_icon!("undo-2"),
    kit_icon!("user"),
    kit_icon!("window-close"),
    kit_icon!("window-maximize"),
    kit_icon!("window-minimize"),
    kit_icon!("window-restore"),
];

/// The Allo faces, one per weight the interface uses, so none is synthesized.
const FONTS: [&[u8]; 5] = [
    include_bytes!("../../../assets/fonts/Allo-Regular.ttf"),
    include_bytes!("../../../assets/fonts/Allo-Medium.ttf"),
    include_bytes!("../../../assets/fonts/Allo-SemiBold.ttf"),
    include_bytes!("../../../assets/fonts/Allo-Bold.ttf"),
    include_bytes!("../../../assets/fonts/Allo-ExtraBold.ttf"),
];

/// Overture's icons over the kit's own component icons.
#[derive(Debug, Clone, Copy, Default)]
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        if let Some(source) = path.strip_prefix("bold/") {
            if let Some((_, bytes)) = ICON_FILES.iter().find(|(name, _)| *name == source) {
                // Phosphor Bold draws 24-unit lines on the 256-unit grid; an
                // 8-unit stroke around the 16-unit outlines reaches the same weight.
                let svg = std::str::from_utf8(bytes)?.replacen(
                    "<svg ",
                    r#"<svg stroke="currentColor" stroke-width="8" stroke-linejoin="round" "#,
                    1,
                );
                return Ok(Some(Cow::Owned(svg.into_bytes())));
            }
            return Ok(None);
        }
        if let Some(source) = path.strip_prefix("menu/") {
            if let Some((_, bytes)) = ICON_FILES.iter().find(|(name, _)| *name == source) {
                // Thicken the 16-unit Phosphor outlines to 21 on the 256-unit grid.
                // A separate asset path keeps the original weight outside menus.
                let svg = std::str::from_utf8(bytes)?.replacen(
                    "<svg ",
                    r#"<svg stroke="currentColor" stroke-width="5" stroke-linejoin="round" "#,
                    1,
                );
                return Ok(Some(Cow::Owned(svg.into_bytes())));
            }
            return Ok(None);
        }
        match ICON_FILES
            .iter()
            .chain(KIT_ICON_FILES)
            .find(|(name, _)| *name == path)
        {
            Some((_, bytes)) => Ok(Some(Cow::Borrowed(bytes))),
            None => gpui::assets::Assets.load(path),
        }
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        let mut all = gpui::assets::Assets.list(path)?;
        all.extend(
            ICON_FILES
                .iter()
                .chain(KIT_ICON_FILES)
                .map(|(name, _)| *name)
                .filter(|name| name.starts_with(path))
                .map(SharedString::from),
        );
        all.sort();
        all.dedup();
        Ok(all)
    }
}

/// Makes the Allo family available to every window.
///
/// # Errors
///
/// Returns the text system's error when it cannot read the faces.
pub fn load_fonts(cx: &App) -> gpui::Result<()> {
    cx.text_system()
        .add_fonts(FONTS.iter().map(|&face| Cow::Borrowed(face)).collect())
}

/// `icon` at Phosphor Bold's weight, drawn `size` pixels square in `color`.
#[must_use]
pub fn bold_icon(icon: Icon, size: f32, color: Hsla) -> Svg {
    svg()
        .path(format!("bold/{}", icon.path()))
        .size(px(size))
        .flex_none()
        .text_color(color)
}

/// `icon` drawn `size` pixels square in `color`.
#[must_use]
pub fn icon(icon: Icon, size: f32, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .size(px(size))
        .flex_none()
        .text_color(color)
}
