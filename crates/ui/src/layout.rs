//! Responsive window geometry, spacing and typography.
//!
//! Measuring would lag a frame behind a resize; the shell's fixed columns
//! make the content width a simple subtraction.

// Rust guideline compliant 2026-10-09

use gpui::Window;

/// Narrowest the content area is assumed to be.
const MIN_CONTENT: f32 = 320.0;

/// The GPUI frame reserves a shadow and, on Linux CSD, a one-pixel border on untiled edges.
pub(crate) fn viewport(window: &Window) -> gpui::Size<gpui::Pixels> {
    let mut size = window.viewport_size();
    if let gpui::Decorations::Client { tiling } = window.window_decorations() {
        let pad = crate::kit::window_paddings(window);
        let (border_x, border_y) = if cfg!(target_os = "linux") {
            (
                gpui::px(f32::from(!tiling.left) + f32::from(!tiling.right)),
                gpui::px(f32::from(!tiling.top) + f32::from(!tiling.bottom)),
            )
        } else {
            (gpui::px(0.0), gpui::px(0.0))
        };
        size.width -= pad.left + pad.right + border_x;
        size.height -= pad.top + pad.bottom + border_y;
    }
    size
}

/// Width available to a page's content, inside its padding.
#[must_use]
pub fn content_width(window: &Window, router: &crate::nav::Router) -> f32 {
    let viewport = f32::from(crate::layout::viewport(window).width);
    let panel = side_panel_width(window, router);
    (viewport - crate::tokens::PANEL_INSET - panel - 2.0 * page_padding(window)).max(MIN_CONTENT)
}

/// Height of the window.
#[must_use]
pub fn window_height(window: &Window) -> f32 {
    f32::from(crate::layout::viewport(window).height)
}

/// Logical sizes for the current frame. GPUI already divides the viewport by
/// the display scale, so only image decoding needs the physical pixel ratio.
#[derive(Clone, Copy, Debug)]
pub(crate) struct LayoutMetrics {
    pub scale: f32,
    pub text: f32,
    pub nav: f32,
    pub player: f32,
    pub row: f32,
    pub cover: f32,
}

impl LayoutMetrics {
    pub fn current(window: &Window, config: &overture_system::Config) -> Self {
        let size = viewport(window);
        Self::new(size.width.into(), size.height.into(), config)
    }

    pub(crate) fn new(width: f32, height: f32, config: &overture_system::Config) -> Self {
        // Short ultrawide windows have the same vertical budget as a 16:9 window.
        let span = width.min(height * 16. / 9.);
        let auto = if span < 1920. {
            0.88 + 0.12 * ((span - 900.) / 1020.).clamp(0., 1.)
        } else if span < 2560. {
            1. + 0.15 * (span - 1920.) / 640.
        } else {
            1.15 + 0.25 * ((span - 2560.) / 1280.).min(1.)
        };
        let scale = if config.ui_scale == 0 {
            auto
        } else {
            f32::from(config.ui_scale) / 100.
        };
        let spacing = scale
            * match config.density {
                0 => 0.88,
                2 => 1.12,
                _ => 1.,
            };
        let text = ((13. + (scale - 1.) * 8.) * f32::from(config.text_scale) / 100.)
            .clamp(12., 21.)
            .round();
        // Tall enough for a readable disc without taking over small screens
        // (720p through 4K), while honoring manual scaling settings.
        let base_player = (114. * spacing).max(text * 3.0 + 66.);
        let player_cap = if config.ui_scale == 0 && config.density <= 1 && config.text_scale <= 100
        {
            (height * 0.14).clamp(96., 144.)
        } else {
            (height * 0.22).max(98.)
        };
        Self {
            scale,
            text,
            nav: (46. * spacing).max(text + 27.).round(),
            // Two rows: the controls, and the seek bar with its times under them.
            player: base_player.min(player_cap).max(96.).round(),
            row: (46. * spacing).max(text * 3.3).round(),
            // Step cover sizing by 4 px so resize drags do not churn card and icon caches.
            cover: ((132. * spacing).clamp(104., 172.) / 4.0).round() * 4.0,
        }
    }

    pub fn now_playing_edge(self, width: f32, height: f32) -> f32 {
        (height - self.chrome() - 64. - 6. * self.text)
            .clamp(64., 960.)
            .min(width * 0.86)
    }

    pub fn chrome(self) -> f32 {
        crate::tokens::CAPTION + self.nav + self.player + crate::tokens::PANEL_INSET
    }
}

/// Resolve explicit type sizes against the window's body font.
pub(crate) fn font(size: f32) -> gpui::Rems {
    gpui::rems(size / crate::tokens::TEXT)
}

/// Minimum width the lyrics side panel can be shrunk to, in pixels.
pub const LYRICS_MIN_WIDTH: f32 = 220.0;

/// Width the open side panel takes beside the page, or zero.
///
/// The shell lays the panel out at exactly this width and every page sizes
/// itself from [`content_width`], so the two always agree. The lyrics panel
/// keeps the width the user dragged it to, and takes none while expanded,
/// since it then covers the page instead of sitting beside it.
pub(crate) fn side_panel_width(window: &Window, router: &crate::nav::Router) -> f32 {
    match router.panel {
        None => 0.0,
        Some(crate::nav::Panel::Lyrics) if router.lyrics_expanded => 0.0,
        Some(crate::nav::Panel::Lyrics) => lyrics_panel_width(window, router.lyrics_width),
        Some(_) => panel_width(window),
    }
}

/// Width of the queue panel, never more than [`side_room`] leaves.
pub(crate) fn panel_width(window: &Window) -> f32 {
    let width = viewport(window).width.into();
    panel_for(width).min(side_room_for(width))
}

/// Widest a side panel gets in a window `width` wide.
///
/// The page beside it keeps [`MIN_CONTENT`] inside its padding, so a page
/// never has to lay itself out wider than the room it really has.
pub(crate) fn side_room_for(width: f32) -> f32 {
    (width - crate::tokens::PANEL_INSET - MIN_CONTENT - 2.0 * padding_for(width)).max(0.0)
}

/// Resolves the lyrics panel width, clamping any user-dragged width to the window.
pub(crate) fn lyrics_panel_width(window: &Window, custom: Option<f32>) -> f32 {
    let room = side_room_for(viewport(window).width.into());
    // In a window too narrow for both, the panel gives way rather than the page.
    custom
        .unwrap_or_else(|| panel_width(window))
        .clamp(LYRICS_MIN_WIDTH.min(room), room)
}

pub(crate) fn panel_for(width: f32) -> f32 {
    (width * 0.10 + 108.).clamp(240., 440.)
}

/// Width of the playlists directory column in a window `width` wide.
pub(crate) fn playlist_sidebar_for(width: f32) -> f32 {
    (width * 0.18).clamp(168., crate::tokens::SIDE).round()
}

/// Width of the playlists directory column for `window`.
pub(crate) fn playlist_sidebar_width(window: &Window) -> f32 {
    playlist_sidebar_for(viewport(window).width.into())
}

pub(crate) fn page_padding(window: &Window) -> f32 {
    padding_for(viewport(window).width.into())
}

pub(crate) fn padding_for(width: f32) -> f32 {
    (width / 106.).clamp(16., 32.).round()
}

#[cfg(test)]
mod tests {
    use super::*;
    use overture_system::Config;

    #[test]
    fn desktop_and_fractional_display_matrix() {
        let config = Config::default();
        for (x, y, dpr) in [
            (720., 520., 1.),
            (1280., 720., 1.),
            (1366., 768., 1.),
            (1920., 1080., 1.),
            (2560., 1440., 1.),
            (3440., 1440., 1.),
            (3840., 2160., 1.),
            (3840., 2160., 1.25),
            (3840., 2160., 1.5),
            (3840., 2160., 1.75),
            (3840., 2160., 2.),
        ] {
            let (w, h) = (x / dpr, y / dpr);
            let m = LayoutMetrics::new(w, h, &config);
            let content = w - panel_for(w) - 2. * padding_for(w) - crate::tokens::PANEL_INSET;
            assert!(content >= MIN_CONTENT);
            assert!(m.now_playing_edge(content, h) + m.chrome() + m.text * 6. <= h);
            assert!(m.row >= m.text * 3.);
            assert!(m.text >= 12.);
            if dpr == 2. {
                assert_eq!(m.cover, LayoutMetrics::new(1920., 1080., &config).cover);
            }
        }
    }

    #[test]
    fn side_panels_always_leave_the_page_its_minimum() {
        for w in (720..=4000).step_by(7) {
            let w = w as f32;
            let room = side_room_for(w);
            assert!(room >= LYRICS_MIN_WIDTH, "no room for lyrics at {w}");
            assert!(panel_for(w).min(room) <= room);
            let content = w - crate::tokens::PANEL_INSET - room - 2. * padding_for(w);
            assert!((content - MIN_CONTENT).abs() < 0.01, "page squeezed at {w}");
        }
    }

    #[test]
    fn density_and_text_can_be_changed_independently() {
        let mut config = Config {
            ui_scale: 110,
            ..Config::default()
        };
        let sized = |c: &Config| LayoutMetrics::new(1920., 1080., c);
        let base = sized(&config);
        config.density = 2;
        let roomy = sized(&config);
        assert!(roomy.row > base.row);
        assert_eq!(roomy.text, base.text);
        config.text_scale = 125;
        assert!(sized(&config).text > base.text);
        assert_eq!(sized(&config).cover, roomy.cover);
    }

    #[test]
    fn player_and_playlist_sidebar_compact_on_smaller_screens() {
        let config = Config::default();
        let small = LayoutMetrics::new(720., 520., &config);
        let laptop = LayoutMetrics::new(1366., 768., &config);
        let fhd = LayoutMetrics::new(1920., 1080., &config);
        let qhd = LayoutMetrics::new(2560., 1440., &config);
        let uhd = LayoutMetrics::new(3840., 2160., &config);

        assert!(small.player >= 96. && small.player < laptop.player);
        assert!(laptop.player < fhd.player);
        assert!(
            fhd.player <= 118.,
            "1080p player stayed sleek: {}",
            fhd.player
        );
        assert!(fhd.player < qhd.player);
        assert!(qhd.player < uhd.player);
        assert!(uhd.player <= 144., "4K player stayed sleek: {}", uhd.player);

        assert!(playlist_sidebar_for(720.) < playlist_sidebar_for(1366.));
        assert!(playlist_sidebar_for(1366.) <= crate::tokens::SIDE);

        assert!(small.cover >= 104. && small.cover < fhd.cover);
        assert!(
            fhd.cover <= 140.,
            "1080p cover stayed compact: {}",
            fhd.cover
        );
        assert!(fhd.cover < qhd.cover);
        assert!(qhd.cover < uhd.cover);
        assert!(uhd.cover <= 176., "4K cover stayed compact: {}", uhd.cover);
        assert_eq!(playlist_sidebar_for(2560.), crate::tokens::SIDE);
    }

    #[test]
    fn text_and_cover_quantize_across_resize_drag() {
        let config = Config::default();
        for w in (800..=3840).step_by(17) {
            let m = LayoutMetrics::new(w as f32, (w as f32 * 9. / 16.).round(), &config);
            assert_eq!(m.text, m.text.round(), "fractional text at width {w}");
            assert_eq!(m.cover % 4.0, 0.0, "unquantized cover at width {w}");
        }
    }
}
