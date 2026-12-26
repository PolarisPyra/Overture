//! Top-level window wrapper: Linux CSD border/resize handles and active menu overlays.

use std::cell::RefCell;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyView, AnyWindowHandle, App, AppContext as _, Context, Entity, IntoElement, ParentElement,
    Render, Styled, Task, Window, WindowOptions, div, relative,
};
#[cfg(target_os = "linux")]
use gpui::{
    Corners, CursorStyle, Decorations, InteractiveElement as _, MouseButton, Pixels, ResizeEdge,
    prelude::FluentBuilder as _, px,
};

use crate::kit::menu;
#[cfg(target_os = "linux")]
use crate::kit::title_bar::window_corner_radii;
use crate::theme::{self, palette};

/// Resize hit strip thickness along untiled window edges on Linux CSD windows.
#[cfg(target_os = "linux")]
const RESIZE_EDGE: Pixels = px(4.0);

/// Resize hit square size at untiled window corners on Linux CSD windows.
#[cfg(target_os = "linux")]
const RESIZE_CORNER: Pixels = px(8.0);

/// Wraps the application view to provide Linux client-side window borders/resize handles
/// and host top-level popup/context menus above all content.
pub struct Root {
    view: AnyView,
}

impl fmt::Debug for Root {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Root").finish_non_exhaustive()
    }
}

impl Root {
    /// Creates a new root view wrapping `view`.
    #[must_use]
    pub fn new(view: impl Into<AnyView>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let window_id = window.window_handle().window_id();
        cx.on_release(move |_, cx| menu::clear_window(window_id, cx))
            .detach();
        #[cfg(target_os = "linux")]
        {
            window.set_client_inset(px(0.0));
            window.set_client_corner_radii(window_corner_radii(window, cx));
        }
        Self { view: view.into() }
    }
}

impl Render for Root {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let content = div().relative().size_full().child(self.view.clone());

        #[cfg(target_os = "linux")]
        {
            if let Decorations::Client { tiling } = window.window_decorations() {
                let radii = window_corner_radii(window, cx);
                window.set_client_inset(px(0.0));
                window.set_client_corner_radii(radii);
                let border_color = palette.fg.alpha(0.14);
                let resizable = !window.is_fullscreen() && !window.is_maximized();

                let resize_edge = |edge: ResizeEdge, cursor: CursorStyle| {
                    div()
                        .absolute()
                        .occlude()
                        .cursor(cursor)
                        .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                            cx.stop_propagation();
                            window.start_window_resize(edge);
                        })
                };

                let frame = div()
                    .relative()
                    .size_full()
                    .rounded_tl(radii.top_left)
                    .rounded_tr(radii.top_right)
                    .rounded_bl(radii.bottom_left)
                    .rounded_br(radii.bottom_right)
                    .when(!tiling.top, |d| d.border_t_1())
                    .when(!tiling.bottom, |d| d.border_b_1())
                    .when(!tiling.left, |d| d.border_l_1())
                    .when(!tiling.right, |d| d.border_r_1())
                    .border_color(border_color)
                    .child(content);

                return div()
                    .relative()
                    .size_full()
                    .font(theme::font())
                    .text_color(palette.fg)
                    .line_height(relative(1.35))
                    .child(frame)
                    .when(resizable && !tiling.top, |d| {
                        d.child(
                            resize_edge(ResizeEdge::Top, CursorStyle::ResizeUpDown)
                                .top_0()
                                .left(RESIZE_CORNER)
                                .right(RESIZE_CORNER)
                                .h(RESIZE_EDGE),
                        )
                    })
                    .when(resizable && !tiling.bottom, |d| {
                        d.child(
                            resize_edge(ResizeEdge::Bottom, CursorStyle::ResizeUpDown)
                                .bottom_0()
                                .left(RESIZE_CORNER)
                                .right(RESIZE_CORNER)
                                .h(RESIZE_EDGE),
                        )
                    })
                    .when(resizable && !tiling.left, |d| {
                        d.child(
                            resize_edge(ResizeEdge::Left, CursorStyle::ResizeLeftRight)
                                .left_0()
                                .top(RESIZE_CORNER)
                                .bottom(RESIZE_CORNER)
                                .w(RESIZE_EDGE),
                        )
                    })
                    .when(resizable && !tiling.right, |d| {
                        d.child(
                            resize_edge(ResizeEdge::Right, CursorStyle::ResizeLeftRight)
                                .right_0()
                                .top(RESIZE_CORNER)
                                .bottom(RESIZE_CORNER)
                                .w(RESIZE_EDGE),
                        )
                    })
                    .when(resizable && !tiling.top && !tiling.left, |d| {
                        d.child(
                            resize_edge(ResizeEdge::TopLeft, CursorStyle::ResizeUpLeftDownRight)
                                .top_0()
                                .left_0()
                                .size(RESIZE_CORNER),
                        )
                    })
                    .when(resizable && !tiling.top && !tiling.right, |d| {
                        d.child(
                            resize_edge(ResizeEdge::TopRight, CursorStyle::ResizeUpRightDownLeft)
                                .top_0()
                                .right_0()
                                .size(RESIZE_CORNER),
                        )
                    })
                    .when(resizable && !tiling.bottom && !tiling.left, |d| {
                        d.child(
                            resize_edge(
                                ResizeEdge::BottomLeft,
                                CursorStyle::ResizeUpRightDownLeft,
                            )
                            .bottom_0()
                            .left_0()
                            .size(RESIZE_CORNER),
                        )
                    })
                    .when(resizable && !tiling.bottom && !tiling.right, |d| {
                        d.child(
                            resize_edge(
                                ResizeEdge::BottomRight,
                                CursorStyle::ResizeUpLeftDownRight,
                            )
                            .bottom_0()
                            .right_0()
                            .size(RESIZE_CORNER),
                        )
                    })
                    .children(menu::render_active(window, cx));
            }
            window.set_client_inset(px(0.0));
            window.set_client_corner_radii(Corners::default());
        }

        content
            .font(theme::font())
            .text_color(palette.fg)
            .line_height(relative(1.35))
            .children(menu::render_active(window, cx))
    }
}

/// Opens a window wrapped in [`Root`] and returns its handle and inner view.
pub fn open_window<V: Render>(
    options: WindowOptions,
    cx: &mut App,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
) -> Task<gpui::Result<(AnyWindowHandle, Entity<V>)>> {
    let built: Rc<RefCell<Option<Entity<V>>>> = Rc::new(RefCell::new(None));
    let built_inner = Rc::clone(&built);
    let window = cx.open_window(options, move |window, cx| {
        let view = build(window, cx);
        *built_inner.borrow_mut() = Some(view.clone());
        cx.new(|cx| Root::new(view, window, cx))
    });
    cx.spawn(async move |_| {
        let window = window.await?;
        let view = built
            .borrow_mut()
            .take()
            .expect("open_window ran its build closure");
        Ok((window.into(), view))
    })
}
