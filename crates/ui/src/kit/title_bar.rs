//! Native client-side title bar and window frame geometry helpers.
//!
//! On Windows, dragging, snapping, double-click maximize/restore, right-click system
//! menu, and caption button interactions are delegated natively to GPUI's Win32 backend
//! via [`WindowControlArea`]. On Linux and macOS, client-side dragging and button
//! layouts are handled in GPUI.

use std::fmt;

use gpui::{
    AnyElement, App, Corners, Decorations, Edges, InteractiveElement as _, IntoElement,
    ParentElement, Pixels, Refineable as _, RenderOnce, Role, StatefulInteractiveElement as _,
    StyleRefinement, Styled, TitlebarOptions, Window, WindowButton, WindowButtonLayout,
    WindowControlArea, WindowOptions, div, prelude::FluentBuilder as _, px, rems, svg,
};
#[cfg(not(target_os = "windows"))]
use gpui::{Context, MouseButton, Render};
#[cfg(target_os = "linux")]
use gpui::Subscription;

#[cfg(not(target_os = "windows"))]
use crate::kit::InteractiveElementExt as _;
use crate::theme::palette;

/// Default height of the title bar and width of each window control button.
pub const TITLE_BAR_HEIGHT: Pixels = px(34.0);

/// Inset reserved on the left on macOS for native traffic lights.
const MACOS_TRAFFIC_LIGHT_PADDING: Pixels = px(80.0);

/// Outer frame padding around the window content.
///
/// Overture renders its Linux client-side frame flush with the surface bounds
/// (no outer shadow margin), so padding is zero on all platforms.
#[must_use]
pub fn window_paddings(_window: &Window) -> Edges<Pixels> {
    Edges::default()
}

/// Corner radii of the window chrome for non-tiled client-side edges.
#[must_use]
pub fn window_corner_radii(window: &Window, _cx: &App) -> Corners<Pixels> {
    let Decorations::Client { tiling } = window.window_decorations() else {
        return Corners::default();
    };
    let radius = px(crate::tokens::RADIUS_WINDOW);
    let corner = |rounded: bool| if rounded { radius } else { px(0.0) };
    Corners {
        top_left: corner(!tiling.top && !tiling.left),
        top_right: corner(!tiling.top && !tiling.right),
        bottom_left: corner(!tiling.bottom && !tiling.left),
        bottom_right: corner(!tiling.bottom && !tiling.right),
    }
}

/// Custom title bar rendered at the top of the window.
#[derive(IntoElement)]
pub struct TitleBar {
    style: StyleRefinement,
    children: Vec<AnyElement>,
}

impl fmt::Debug for TitleBar {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("TitleBar")
            .field("children", &self.children.len())
            .finish_non_exhaustive()
    }
}

impl Default for TitleBar {
    fn default() -> Self {
        Self::new()
    }
}

impl TitleBar {
    /// Creates an empty title bar with platform window controls.
    #[must_use]
    pub fn new() -> Self {
        Self {
            style: StyleRefinement::default(),
            children: Vec::new(),
        }
    }

    /// Default [`TitlebarOptions`] compatible with [`TitleBar`].
    #[must_use]
    pub fn title_bar_options() -> TitlebarOptions {
        TitlebarOptions {
            title: Some("Overture".into()),
            appears_transparent: true,
            traffic_light_position: Some(gpui::point(px(9.0), px(9.0))),
        }
    }

    /// Default [`WindowOptions`] base for a window rendering [`TitleBar`].
    #[must_use]
    pub fn window_options() -> WindowOptions {
        WindowOptions {
            titlebar: Some(Self::title_bar_options()),
            app_owns_titlebar_drag: true,
            ..Default::default()
        }
    }
}

impl Styled for TitleBar {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl ParentElement for TitleBar {
    fn extend(&mut self, elements: impl IntoIterator<Item = AnyElement>) {
        self.children.extend(elements);
    }
}

#[derive(Clone, Copy)]
enum ControlKind {
    Minimize,
    Restore,
    Maximize,
    Close,
}

impl ControlKind {
    fn id(self) -> &'static str {
        match self {
            Self::Minimize => "window-minimize",
            Self::Restore => "window-restore",
            Self::Maximize => "window-maximize",
            Self::Close => "window-close",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Minimize => "Minimize",
            Self::Restore => "Restore",
            Self::Maximize => "Maximize",
            Self::Close => "Close",
        }
    }

    fn icon_path(self) -> &'static str {
        match self {
            Self::Minimize => "icons/window-minimize.svg",
            Self::Restore => "icons/window-restore.svg",
            Self::Maximize => "icons/window-maximize.svg",
            Self::Close => "icons/window-close.svg",
        }
    }

    #[cfg(target_os = "windows")]
    fn window_control_area(self) -> WindowControlArea {
        match self {
            Self::Minimize => WindowControlArea::Min,
            Self::Restore | Self::Maximize => WindowControlArea::Max,
            Self::Close => WindowControlArea::Close,
        }
    }

    fn is_close(self) -> bool {
        matches!(self, Self::Close)
    }
}

fn button_layout(_cx: &App) -> WindowButtonLayout {
    #[cfg(target_os = "linux")]
    {
        _cx.button_layout()
            .unwrap_or_else(WindowButtonLayout::linux_default)
    }
    #[cfg(not(target_os = "linux"))]
    {
        WindowButtonLayout {
            left: [None; gpui::MAX_BUTTONS_PER_SIDE],
            right: [
                Some(WindowButton::Minimize),
                Some(WindowButton::Maximize),
                Some(WindowButton::Close),
            ],
        }
    }
}

fn supported_buttons(
    side: [Option<WindowButton>; gpui::MAX_BUTTONS_PER_SIDE],
    controls: gpui::WindowControls,
) -> Vec<WindowButton> {
    side.into_iter()
        .flatten()
        .filter(|button| match button {
            WindowButton::Minimize => controls.minimize,
            WindowButton::Maximize => controls.maximize,
            WindowButton::Close => true,
        })
        .collect()
}

fn render_window_controls(
    id: &'static str,
    side: [Option<WindowButton>; gpui::MAX_BUTTONS_PER_SIDE],
    corner_radii: Corners<Pixels>,
    window: &Window,
    cx: &App,
) -> Option<AnyElement> {
    if cfg!(target_os = "macos") {
        return None;
    }
    #[cfg(target_os = "linux")]
    if !matches!(window.window_decorations(), Decorations::Client { .. }) {
        return None;
    }

    let buttons = supported_buttons(side, window.window_controls());
    if buttons.is_empty() {
        return None;
    }

    let count = buttons.len();
    let palette = palette(cx);
    let close_hover_bg = palette.err;
    let close_active_bg = palette.err.alpha(0.8);
    let close_hover_fg = palette.on_accent;
    let normal_hover_bg = palette.bg4;
    let normal_active_bg = palette.bg3;
    let normal_hover_fg = palette.fg;

    let row = div()
        .id(id)
        .flex()
        .flex_row()
        .items_center()
        .flex_shrink_0()
        .h_full()
        .children(buttons.into_iter().enumerate().map(|(ix, button)| {
            let kind = match button {
                WindowButton::Minimize => ControlKind::Minimize,
                WindowButton::Maximize if window.is_maximized() => ControlKind::Restore,
                WindowButton::Maximize => ControlKind::Maximize,
                WindowButton::Close => ControlKind::Close,
            };
            let (hover_bg, active_bg, hover_fg) = if kind.is_close() {
                (close_hover_bg, close_active_bg, close_hover_fg)
            } else {
                (normal_hover_bg, normal_active_bg, normal_hover_fg)
            };
            let tl = if ix == 0 {
                corner_radii.top_left
            } else {
                px(0.0)
            };
            let tr = if ix + 1 == count {
                corner_radii.top_right
            } else {
                px(0.0)
            };

            let group_name = kind.id();
            let control = div()
                .id(kind.id())
                .group(group_name)
                .role(Role::Button)
                .aria_label(kind.label())
                .flex()
                .occlude()
                .w(TITLE_BAR_HEIGHT)
                .h_full()
                .flex_shrink_0()
                .justify_center()
                .items_center()
                .rounded_tl(tl)
                .rounded_tr(tr);

            #[cfg(target_os = "windows")]
            {
                let enabled = match kind {
                    ControlKind::Minimize => window.is_minimizable(),
                    ControlKind::Maximize | ControlKind::Restore => window.is_resizable(),
                    ControlKind::Close => true,
                };
                let rest_fg = if !enabled {
                    palette.fg2.opacity(0.45)
                } else if window.is_window_active() {
                    palette.fg
                } else {
                    palette.fg2
                };
                let icon_el = svg()
                    .path(kind.icon_path())
                    .size(px(14.0))
                    .flex_none()
                    .text_color(rest_fg)
                    .when(enabled, |this| {
                        this.group_hover(group_name, move |style| style.text_color(hover_fg))
                    });

                control
                    .text_color(rest_fg)
                    .when(enabled, |this| {
                        this.hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                            .active(move |style| style.bg(active_bg).text_color(hover_fg))
                    })
                    .window_control_area(kind.window_control_area())
                    .child(icon_el)
            }

            #[cfg(not(target_os = "windows"))]
            {
                let is_linux = cfg!(target_os = "linux");
                let icon_el = svg()
                    .path(kind.icon_path())
                    .size(px(14.0))
                    .flex_none()
                    .text_color(palette.fg)
                    .group_hover(group_name, move |style| style.text_color(hover_fg));
                control
                    .cursor_pointer()
                    .text_color(palette.fg)
                    .hover(move |style| style.bg(hover_bg).text_color(hover_fg))
                    .active(move |style| style.bg(active_bg).text_color(hover_fg))
                    .when(is_linux, |this| {
                        this.on_mouse_down(MouseButton::Left, |_, window, cx| {
                            window.prevent_default();
                            cx.stop_propagation();
                        })
                        .on_click(move |_, window, cx| {
                            cx.stop_propagation();
                            match kind {
                                ControlKind::Minimize => window.minimize_window(),
                                ControlKind::Restore | ControlKind::Maximize => {
                                    window.zoom_window()
                                }
                                ControlKind::Close => window.remove_window(),
                            }
                        })
                    })
                    .child(icon_el)
            }
        }));

    Some(row.into_any_element())
}

#[cfg(not(target_os = "windows"))]
struct DragState {
    should_move: bool,
    #[cfg(target_os = "linux")]
    _button_layout: Subscription,
}

#[cfg(not(target_os = "windows"))]
impl Render for DragState {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

impl RenderOnce for TitleBar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        #[cfg(not(target_os = "windows"))]
        let is_client_decorated = matches!(window.window_decorations(), Decorations::Client { .. });
        let is_linux = cfg!(target_os = "linux");
        let is_macos = cfg!(target_os = "macos");

        #[cfg(not(target_os = "windows"))]
        let state = window.use_state(cx, |_window, _state_cx| DragState {
            should_move: false,
            #[cfg(target_os = "linux")]
            _button_layout: _state_cx
                .observe_button_layout_changed(_window, |_, window, _| window.refresh()),
        });

        let palette = palette(cx);
        let radii = window_corner_radii(window, cx);
        let layout = button_layout(cx);

        let left_padding = if is_macos && !window.is_fullscreen() {
            MACOS_TRAFFIC_LIGHT_PADDING
        } else if is_macos {
            rems(0.75).to_pixels(window.rem_size())
        } else {
            px(0.0)
        };

        let start_corner = Corners {
            top_left: radii.top_left,
            ..Default::default()
        };
        let end_corner = Corners {
            top_right: radii.top_right,
            ..Default::default()
        };

        let start_controls = if is_linux {
            render_window_controls("window-controls-start", layout.left, start_corner, window, cx)
        } else {
            None
        };
        let end_controls =
            render_window_controls("window-controls-end", layout.right, end_corner, window, cx);

        let mut bar = div()
            .id("title-bar")
            .window_control_area(WindowControlArea::Drag)
            .flex()
            .flex_row()
            .items_center()
            .justify_between()
            .h(TITLE_BAR_HEIGHT)
            .pl(left_padding)
            .rounded_tl(radii.top_left)
            .rounded_tr(radii.top_right)
            .border_b_1()
            .border_color(palette.line)
            .bg(palette.bg)
            .text_color(palette.fg);

        bar.style().refine(&self.style);

        // On Windows, dragging, double-clicking, snapping, and right-click system menu
        // are handled natively by GPUI's Win32 backend via `WindowControlArea`.
        #[cfg(not(target_os = "windows"))]
        let bar = bar
            .when(is_linux, |this| {
                this.on_double_click(|_, window, _| window.zoom_window())
            })
            .when(is_macos, |this| {
                this.on_double_click(|_, window, _| window.titlebar_double_click())
            })
            .on_mouse_down_out(window.listener_for(&state, |state, _, _, _| {
                state.should_move = false;
            }))
            .on_mouse_down(
                MouseButton::Left,
                window.listener_for(&state, |state, _, window, _| {
                    state.should_move = !window.default_prevented();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                window.listener_for(&state, |state, _, _, _| {
                    state.should_move = false;
                }),
            )
            .on_mouse_move(window.listener_for(
                &state,
                |state, event: &gpui::MouseMoveEvent, window, cx| {
                    if event.pressed_button != Some(MouseButton::Left) {
                        state.should_move = false;
                        return;
                    }
                    if state.should_move {
                        state.should_move = false;
                        cx.stop_active_drag(window);
                        window.start_window_move();
                    }
                },
            ));

        let inner_bar = div()
            .id("bar")
            .flex()
            .flex_row()
            .items_center()
            .h_full()
            .justify_between()
            .flex_shrink_0()
            .flex_1()
            .min_w_0();

        #[cfg(not(target_os = "windows"))]
        let inner_bar = inner_bar
            .when(is_linux && window.is_fullscreen(), |this| {
                this.pl(rems(0.75))
            })
            .when(is_linux && is_client_decorated, |this| {
                this.child(
                    div()
                        .top_0()
                        .left_0()
                        .absolute()
                        .size_full()
                        .on_mouse_down(MouseButton::Right, |ev, window, _| {
                            window.show_window_menu(ev.position);
                        }),
                )
            });

        let inner_bar = inner_bar.children(self.children);

        div().flex_shrink_0().child(
            bar.children(start_controls)
                .child(inner_bar)
                .children(end_controls),
        )
    }
}
