//! A short message above the player bar, with an optional action such as Undo.
//!
//! Like dialogs, toasts live in a global the app view draws on top of the
//! window. A newer toast replaces the one showing; each disappears on its
//! own after [`LIFETIME`].

// Rust guideline compliant 2026-10-09

use std::{rc::Rc, time::Duration};

use gpui::{
    AnyElement, App, FontWeight, Global, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, div, px,
};

use crate::{
    assets::{Icon, icon},
    theme::palette,
    tokens::TEXT_SMALL,
};

/// How long a toast stays on screen.
const LIFETIME: Duration = Duration::from_secs(6);
/// Gap between the toast and the bottom of the page area.
const BOTTOM: f32 = 18.0;

/// Called when the user presses Undo.
pub type OnUndo = Rc<dyn Fn(&mut App)>;

/// The toast showing, if any.
#[derive(Default)]
struct ToastHost {
    current: Option<Toast>,
    /// Counts toasts, so a timer only dismisses the toast that started it.
    shown: u64,
}

impl Global for ToastHost {}

/// One message and the action offered with it.
struct Toast {
    id: u64,
    message: SharedString,
    action: Option<(SharedString, OnUndo)>,
}

/// Shows `message`, offering Undo when `undo` is given; replaces any toast showing.
pub fn show(message: impl Into<SharedString>, undo: Option<OnUndo>, cx: &mut App) {
    present(
        message.into(),
        undo.map(|undo| (SharedString::from("Undo"), undo)),
        cx,
    );
}

/// Shows `message` with a button labeled `label` that runs `action`.
pub fn show_action(
    message: impl Into<SharedString>,
    label: impl Into<SharedString>,
    action: OnUndo,
    cx: &mut App,
) {
    present(message.into(), Some((label.into(), action)), cx);
}

/// Replaces any toast showing with `message` and `action`.
fn present(message: SharedString, action: Option<(SharedString, OnUndo)>, cx: &mut App) {
    let host = cx.default_global::<ToastHost>();
    host.shown += 1;
    let id = host.shown;
    host.current = Some(Toast {
        id,
        message,
        action,
    });
    cx.spawn(async move |cx| {
        cx.background_executor().timer(LIFETIME).await;
        cx.update(|cx| dismiss_if(id, cx));
    })
    .detach();
    cx.refresh_windows();
}

/// Removes toast `id` if it is still the one showing.
fn dismiss_if(id: u64, cx: &mut App) {
    let host = cx.default_global::<ToastHost>();
    if host.current.as_ref().is_some_and(|toast| toast.id == id) {
        host.current = None;
        cx.refresh_windows();
    }
}

/// The toast to draw at the bottom of the page area, when one is showing.
pub fn overlay(cx: &App) -> Option<AnyElement> {
    let toast = cx.try_global::<ToastHost>()?.current.as_ref()?;
    let palette = palette(cx);
    let id = toast.id;
    let action = toast.action.clone();
    Some(
        div()
            .absolute()
            .left_0()
            .right_0()
            .bottom(px(BOTTOM))
            .flex()
            .justify_center()
            .child(
                div()
                    .id("toast")
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .flex()
                    .items_center()
                    .gap(px(16.0))
                    .pl(px(18.0))
                    .pr(px(8.0))
                    .py(px(8.0))
                    .rounded(px(12.0))
                    .bg(palette.bg3)
                    .border_1()
                    .border_color(palette.line)
                    .shadow_lg()
                    .text_size(crate::layout::font(TEXT_SMALL))
                    .text_color(palette.fg)
                    .child(
                        div()
                            .max_w(px(420.0))
                            .truncate()
                            .child(toast.message.clone()),
                    )
                    .children(action.map(|(label, action)| {
                        div()
                            .id("toast-undo")
                            .px(px(12.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(palette.accent)
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.bg4))
                            .on_click(move |_, _, cx| {
                                dismiss_if(id, cx);
                                action(cx);
                            })
                            .child(label)
                    }))
                    .child(
                        div()
                            .id("toast-close")
                            .px(px(8.0))
                            .py(px(6.0))
                            .rounded(px(8.0))
                            .text_color(palette.fg2)
                            .cursor_pointer()
                            .hover(|style| style.bg(palette.bg4))
                            .on_click(move |_, _, cx| dismiss_if(id, cx))
                            .child(icon(Icon::Close, 14.0, palette.fg2)),
                    ),
            )
            .into_any_element(),
    )
}
