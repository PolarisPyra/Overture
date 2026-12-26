//! Lightweight native UI primitives built directly on upstream `gpui` and `gpui_platform`.
//!
//! Replaces the Longbridge `gpui-kit` / `gpui-component` / `gpui-base` stack with
//! only what Overture actually uses: native title bar, Linux CSD window border and
//! overlay root, vertical scrollbars, popup/context/dropdown menus, and single-line
//! text inputs.

use gpui::{App, ClickEvent, InteractiveElement, StatefulInteractiveElement, Window};

pub mod input;
pub mod menu;
pub mod root;
pub mod scroll;
pub mod title_bar;

pub use self::{
    root::{Root, open_window},
    title_bar::{TITLE_BAR_HEIGHT, TitleBar, window_corner_radii, window_paddings},
};

/// Registers keybindings for the native input and menu primitives.
pub fn init(cx: &mut App) {
    input::init(cx);
    menu::init(cx);
}

/// Extension helpers for GPUI interactive elements.
pub trait InteractiveElementExt: InteractiveElement + StatefulInteractiveElement + Sized {
    /// Runs `listener` on a left-button double click.
    fn on_double_click(
        self,
        listener: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click(move |event, window, cx| {
            if event.click_count() == 2 {
                listener(event, window, cx);
            }
        })
    }
}

impl<E: InteractiveElement + StatefulInteractiveElement> InteractiveElementExt for E {}
