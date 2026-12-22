//! Sizes, spacing and type of the interface, from the Overture web stylesheet.
//!
//! Every value is in logical pixels unless its name says otherwise.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

/// Corner radius of panels, menus and inputs.
pub const RADIUS: f32 = 10.0;
/// Corner radius of track rows and navigation links.
pub const RADIUS_ROW: f32 = 8.0;
/// Corner radius of the floating window, like the desktop's own window frames.
pub const RADIUS_WINDOW: f32 = 10.0;
/// Corner radius of album cards.
pub const RADIUS_CARD: f32 = 16.0;
/// Corner radius of a cover inside a card or hero.
pub const RADIUS_COVER: f32 = 12.0;
/// Corner radius of the small cover in a track row.
pub const RADIUS_THUMB: f32 = 6.0;

/// Height of the column header above album tracks.
pub const ROW_HEADER: f32 = 34.0;
/// Width of the sidebar.
pub const SIDE: f32 = 216.0;
/// Height of the title bar row that holds the window buttons.
pub const CAPTION: f32 = 40.0;
/// Initial list size estimate before the first grid layout.
pub const GRID: f32 = 180.0;
/// Gap between grid columns.
pub const GRID_GAP_X: f32 = 8.0;
/// Gap between grid rows.
pub const GRID_GAP_Y: f32 = 12.0;

/// Inset between the main panel and the window chrome.
pub const PANEL_INSET: f32 = 8.0;
/// Horizontal padding of a page.
pub const PAGE_X: f32 = 20.0;
/// Top padding of a page.
pub const PAGE_TOP: f32 = 16.0;
/// Bottom padding of a page.
pub const PAGE_BOTTOM: f32 = 40.0;

/// Width of the numbers column in a track row.
pub const COL_NUMBER: f32 = 28.0;
/// Width of the duration column in a track row.
pub const COL_DURATION: f32 = 52.0;
/// Edge of the cover in a track row.
pub const THUMB: f32 = 40.0;
/// Edge of the cover in the player bar.
pub const BAR_ART: f32 = 54.0;
/// Edge of the cover in an album hero.
pub const HERO_ART: f32 = 232.0;
/// Edge of the round picture in an artist hero.
pub const HERO_AVATAR: f32 = 200.0;

/// Edge of a small round icon button.
pub const ICON_BUTTON: f32 = 36.0;
/// Edge of a transport button in the player bar.
pub const TRANSPORT_BUTTON: f32 = 40.0;
/// Edge of the play button in the player bar.
pub const PLAY_BUTTON: f32 = 42.0;
/// Edge of a round header action.
pub const ACTION: f32 = 44.0;
/// Edge of the primary header action.
pub const ACTION_PRIMARY: f32 = 52.0;
/// Height of a pill button.
pub const PILL: f32 = 36.0;
/// Lower bound on the closed search pill's width before flex shrinking.
pub const SEARCH_WIDTH: f32 = 170.0;

/// Body text size.
pub const TEXT: f32 = 14.0;
/// Secondary text size.
pub const TEXT_SMALL: f32 = 13.0;
/// Caption text size: times, column headers.
pub const TEXT_CAPTION: f32 = 12.0;
/// Size of section labels in the sidebar.
pub const TEXT_LABEL: f32 = 11.0;
/// Page title size.
pub const TEXT_H1: f32 = 24.0;
/// Section title size.
pub const TEXT_H2: f32 = 18.0;
/// Hero title size.
pub const TEXT_HERO: f32 = 40.0;

/// Icon size in navigation and rows.
pub const ICON: f32 = 20.0;
/// Icon size in transport buttons.
pub const ICON_TRANSPORT: f32 = 24.0;
/// Icon size in small buttons.
pub const ICON_SMALL: f32 = 18.0;

/// How long the volume and seek keys move per press.
pub const SEEK_STEP: Duration = Duration::from_secs(5);
/// How much the volume keys and wheel move per step.
pub const VOLUME_STEP: f32 = 0.05;
