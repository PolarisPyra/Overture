//! Appearance, navigation layout, the mini player and the main window.

// Rust guideline compliant 2026-10-09

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// A top-level page of the main window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Page {
    /// Configurable home screen.
    Home,
    /// Albums grid.
    Albums,
    /// Track artists.
    Artists,
    /// Album artists.
    AlbumArtists,
    /// All songs.
    Songs,
    /// Genres.
    Genres,
    /// Composers.
    Composers,
    /// Release years and decades.
    Years,
    /// Playlists, including smart playlists.
    Playlists,
    /// Folder browser.
    Folders,
    /// Favorite tracks, albums and artists.
    Favorites,
    /// Podcasts.
    Podcasts,
    /// Audiobooks.
    Audiobooks,
    /// Internet radio stations.
    Radios,
    /// Remote sources and their browse views.
    Sources,
}

impl Page {
    /// Every page, in the default sidebar order.
    pub const ALL: [Self; 15] = [
        Self::Home,
        Self::Albums,
        Self::Artists,
        Self::AlbumArtists,
        Self::Songs,
        Self::Genres,
        Self::Composers,
        Self::Years,
        Self::Playlists,
        Self::Folders,
        Self::Favorites,
        Self::Podcasts,
        Self::Audiobooks,
        Self::Radios,
        Self::Sources,
    ];

    /// The name shown in the sidebar.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Home => "Home",
            Self::Albums => "Albums",
            Self::Artists => "Artists",
            Self::AlbumArtists => "Album artists",
            Self::Songs => "Songs",
            Self::Genres => "Genres",
            Self::Composers => "Composers",
            Self::Years => "Years",
            Self::Playlists => "Playlists",
            Self::Folders => "Folders",
            Self::Favorites => "Favorites",
            Self::Podcasts => "Podcasts",
            Self::Audiobooks => "Audiobooks",
            Self::Radios => "Radios",
            Self::Sources => "Sources",
        }
    }
}

/// A sidebar entry and whether it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarItem {
    /// The page the entry opens.
    pub page: Page,
    /// Whether the entry is shown.
    pub visible: bool,
}

/// What a home screen section lists.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HomeSectionKind {
    /// Podcasts and audiobooks in progress.
    ContinueListening,
    /// Recently played albums and playlists.
    RecentlyPlayed,
    /// Recently added albums.
    RecentlyAdded,
    /// Most played albums.
    MostPlayed,
    /// Albums not played for a long time.
    Forgotten,
    /// Random albums.
    RandomAlbums,
    /// Favorite albums and tracks.
    Favorites,
    /// Playlists.
    Playlists,
    /// Automatically generated mixes.
    Mixes,
    /// Most played artists.
    TopArtists,
    /// Newest releases by year.
    NewReleases,
}

/// A home screen section and whether it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct HomeSection {
    /// What the section lists.
    pub kind: HomeSectionKind,
    /// Whether the section is shown.
    pub visible: bool,
}

/// How a page lists its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    /// Cover grid, the default.
    #[default]
    Grid,
    /// Rows with a small cover.
    List,
    /// Dense rows without covers.
    Compact,
}

/// The large now-playing screen's design.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum NowPlayingStyle {
    /// Large cover with controls below, the default.
    #[default]
    Cover,
    /// Blurred cover filling the background.
    Blurred,
    /// Lyrics beside the cover.
    Lyrics,
    /// Text and controls only.
    Minimal,
}

/// A user theme: a name and its palette.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomTheme {
    /// Name shown in the theme list; unique among custom themes.
    pub name: String,
    /// Whether the palette is light, so dependent colors are derived correctly.
    pub light: bool,
    /// Window background as `0xRRGGBB`.
    pub background: u32,
    /// Raised surfaces (cards, panels) as `0xRRGGBB`.
    pub surface: u32,
    /// Primary text as `0xRRGGBB`.
    pub text: u32,
    /// Secondary text as `0xRRGGBB`.
    pub muted: u32,
    /// Accent as `0xRRGGBB`.
    pub accent: u32,
}

/// Size and position of the mini player.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MiniPlayer {
    /// Whether it stays above other windows.
    pub always_on_top: bool,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
    /// Left edge in logical pixels, or `None` to let the system place it.
    pub x: Option<f32>,
    /// Top edge in logical pixels, or `None` to let the system place it.
    pub y: Option<f32>,
}

impl Default for MiniPlayer {
    fn default() -> Self {
        Self {
            always_on_top: true,
            width: 360.0,
            height: 120.0,
            x: None,
            y: None,
        }
    }
}

/// A window's last position and size.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Geometry {
    /// Left edge in logical pixels.
    pub x: f32,
    /// Top edge in logical pixels.
    pub y: f32,
    /// Width in logical pixels.
    pub width: f32,
    /// Height in logical pixels.
    pub height: f32,
    /// Whether the window was maximized.
    pub maximized: bool,
}

/// Main window behavior.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct WindowSettings {
    /// Whether closing the window keeps Overture running in the tray.
    pub close_to_tray: bool,
    /// Whether Overture starts without showing its window.
    pub start_minimized: bool,
    /// Whether the window reopens where it was.
    pub remember_geometry: bool,
    /// The geometry remembered at the last exit.
    pub geometry: Option<Geometry>,
}

/// Appearance and layout of the interface.
///
/// The surface colors and accent themselves are [`crate::Config::theme`] and
/// [`crate::Config::accent`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct InterfaceSettings {
    /// Whether light or dark follows the system: light surfaces when the system
    /// is light, [`crate::Config::theme`] (dark or black) when it is dark.
    pub follow_system: bool,
    /// Whether the accent is taken from the playing track's artwork.
    pub dynamic_theme: bool,
    /// User-made palettes.
    pub custom_themes: Vec<CustomTheme>,
    /// Name of the custom theme in use, or `None` for the built-in surfaces.
    pub active_custom_theme: Option<String>,
    /// Design of the now-playing screen.
    pub now_playing_style: NowPlayingStyle,
    /// Interface font family, or `None` for the default.
    pub font: Option<String>,
    /// Sidebar entries in display order.
    pub sidebar: Vec<SidebarItem>,
    /// Home screen sections in display order.
    pub home: Vec<HomeSection>,
    /// View mode per page; pages not listed use [`ViewMode::Grid`].
    pub views: BTreeMap<Page, ViewMode>,
    /// Cover edge per page in logical pixels; pages not listed use
    /// [`crate::Config::grid_size`].
    pub grid_sizes: BTreeMap<Page, f32>,
    /// Page shown when Overture starts.
    pub start_page: Page,
    /// Whether ratings show in lists.
    pub show_ratings: bool,
    /// Whether the now-playing screen shows a spectrum of the music under the cover.
    pub visualizer: bool,
    /// Whether spacing is reduced throughout.
    pub compact: bool,
    /// The mini player.
    pub mini_player: MiniPlayer,
    /// The main window.
    pub window: WindowSettings,
}

impl Default for InterfaceSettings {
    fn default() -> Self {
        let hidden = [
            Page::Composers,
            Page::Podcasts,
            Page::Audiobooks,
            Page::Radios,
        ];
        let hidden_home = [HomeSectionKind::Forgotten, HomeSectionKind::NewReleases];
        Self {
            follow_system: false,
            dynamic_theme: false,
            custom_themes: Vec::new(),
            active_custom_theme: None,
            now_playing_style: NowPlayingStyle::Cover,
            font: None,
            sidebar: Page::ALL
                .into_iter()
                .map(|page| SidebarItem {
                    page,
                    visible: !hidden.contains(&page),
                })
                .collect(),
            home: HOME_SECTIONS
                .into_iter()
                .map(|kind| HomeSection {
                    kind,
                    visible: !hidden_home.contains(&kind),
                })
                .collect(),
            views: BTreeMap::new(),
            grid_sizes: BTreeMap::new(),
            start_page: Page::Home,
            show_ratings: true,
            visualizer: true,
            compact: false,
            mini_player: MiniPlayer::default(),
            window: WindowSettings {
                remember_geometry: true,
                ..WindowSettings::default()
            },
        }
    }
}

/// Every home section kind, in the default order.
const HOME_SECTIONS: [HomeSectionKind; 11] = [
    HomeSectionKind::ContinueListening,
    HomeSectionKind::RecentlyPlayed,
    HomeSectionKind::RecentlyAdded,
    HomeSectionKind::Mixes,
    HomeSectionKind::MostPlayed,
    HomeSectionKind::Favorites,
    HomeSectionKind::Playlists,
    HomeSectionKind::RandomAlbums,
    HomeSectionKind::TopArtists,
    HomeSectionKind::Forgotten,
    HomeSectionKind::NewReleases,
];

impl InterfaceSettings {
    /// The view mode of `page`.
    #[must_use]
    pub fn view(&self, page: Page) -> ViewMode {
        self.views.get(&page).copied().unwrap_or_default()
    }

    /// Visible sidebar pages in order.
    pub fn visible_pages(&self) -> impl Iterator<Item = Page> + '_ {
        self.sidebar
            .iter()
            .filter(|item| item.visible)
            .map(|item| item.page)
    }

    /// Visible home sections in order.
    pub fn visible_home(&self) -> impl Iterator<Item = HomeSectionKind> + '_ {
        self.home
            .iter()
            .filter(|section| section.visible)
            .map(|section| section.kind)
    }

    /// The custom theme in use, if any.
    #[must_use]
    pub fn custom_theme(&self) -> Option<&CustomTheme> {
        let name = self.active_custom_theme.as_deref()?;
        self.custom_themes.iter().find(|theme| theme.name == name)
    }

    /// Returns a copy whose sidebar and home lists hold every entry exactly once.
    ///
    /// Duplicates keep their first position; entries added in newer versions
    /// are appended hidden, so a saved custom order survives upgrades.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut sidebar: Vec<SidebarItem> = Vec::new();
        for item in &self.sidebar {
            if !sidebar.iter().any(|seen| seen.page == item.page) {
                sidebar.push(*item);
            }
        }
        for page in Page::ALL {
            if !sidebar.iter().any(|seen| seen.page == page) {
                sidebar.push(SidebarItem {
                    page,
                    visible: false,
                });
            }
        }
        let mut home: Vec<HomeSection> = Vec::new();
        for section in &self.home {
            if !home.iter().any(|seen| seen.kind == section.kind) {
                home.push(*section);
            }
        }
        for kind in HOME_SECTIONS {
            if !home.iter().any(|seen| seen.kind == kind) {
                home.push(HomeSection {
                    kind,
                    visible: false,
                });
            }
        }
        Self {
            sidebar,
            home,
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_list_every_page_once() {
        let interface = InterfaceSettings::default();
        assert_eq!(interface.sidebar.len(), Page::ALL.len());
        assert!(interface.visible_pages().any(|page| page == Page::Albums));
        assert!(!interface.visible_pages().any(|page| page == Page::Podcasts));
        assert_eq!(interface.normalized(), interface);
    }

    #[test]
    fn normalized_dedups_and_appends_missing() {
        let interface = InterfaceSettings {
            sidebar: vec![
                SidebarItem {
                    page: Page::Songs,
                    visible: true,
                },
                SidebarItem {
                    page: Page::Songs,
                    visible: false,
                },
            ],
            home: Vec::new(),
            ..InterfaceSettings::default()
        }
        .normalized();
        assert_eq!(
            interface.sidebar[0],
            SidebarItem {
                page: Page::Songs,
                visible: true
            }
        );
        assert_eq!(interface.sidebar.len(), Page::ALL.len());
        assert_eq!(
            interface.visible_pages().collect::<Vec<_>>(),
            vec![Page::Songs]
        );
        assert_eq!(interface.home.len(), HOME_SECTIONS.len());
    }

    #[test]
    fn page_keys_serialize_as_strings() {
        let mut interface = InterfaceSettings::default();
        interface.views.insert(Page::Albums, ViewMode::List);
        let json = serde_json::to_string(&interface).unwrap();
        let back: InterfaceSettings = serde_json::from_str(&json).unwrap();
        assert_eq!(back.view(Page::Albums), ViewMode::List);
        assert_eq!(back.view(Page::Songs), ViewMode::Grid);
    }

    #[test]
    fn custom_theme_lookup() {
        let mut interface = InterfaceSettings::default();
        interface.custom_themes.push(CustomTheme {
            name: "Night".to_owned(),
            light: false,
            background: 0,
            surface: 0x11_1111,
            text: 0xff_ffff,
            muted: 0x99_9999,
            accent: 0xff_0000,
        });
        assert!(interface.custom_theme().is_none());
        interface.active_custom_theme = Some("Night".to_owned());
        assert_eq!(interface.custom_theme().map(|t| t.accent), Some(0xff_0000));
    }
}
