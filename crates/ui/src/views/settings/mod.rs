//! The settings panes and the controls they are built from.
//!
//! Every control here changes [`Config`] through [`Store::change_settings`],
//! which applies the change to the player at once and saves it.

// Rust guideline compliant 2026-10-09

mod app;
mod eq_editor;
mod services;
mod sound;
mod updates;

use gpui::{
    AnyElement, App, ElementId, Entity, FontWeight, InteractiveElement as _, IntoElement as _,
    ParentElement as _, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use overture_system::Config;

use crate::kit::menu::PopupMenuItem;

pub(crate) use self::{
    app::{appearance_rows, shortcuts, styles, window},
    eq_editor::EqEditor,
    services::{device_sync, library_rows, offline, play_on},
    sound::{equalizer, output, playback},
    updates::updates,
};
use crate::{
    assets::{Icon, icon},
    components::controls::switch,
    store::Store,
    theme::Palette,
    views::library_pages::{BUTTON_PAD_X, CONTROL_HEIGHT, select},
};

/// Width of the menus the panes open, before the caret's room is added.
const MENU_WIDTH: f32 = 200.0;
/// Width of the value shown between a stepper's two buttons.
const STEPPER_VALUE_WIDTH: f32 = 96.0;

/// What every settings control needs: the store to change and how to draw.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Kit<'a> {
    /// The store whose settings the controls change.
    pub store: &'a Entity<Store>,
    /// Colors of the current theme.
    pub palette: &'a Palette,
    /// Whether rows stack their control under the label for lack of room.
    pub compact: bool,
}

impl Kit<'_> {
    /// A pane: its title over its rows.
    pub fn pane(&self, title: &'static str, rows: Vec<AnyElement>) -> AnyElement {
        div()
            .w_full()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .max_w(px(820.0))
            .child(
                div()
                    .mb(px(10.0))
                    .text_size(crate::layout::font(18.0))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(rows)
            .into_any_element()
    }

    /// A heading over a group of rows.
    pub fn group(&self, title: &'static str) -> AnyElement {
        div()
            .mt(px(22.0))
            .mb(px(2.0))
            .text_size(crate::layout::font(12.0))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.palette.fg3)
            .child(title.to_uppercase())
            .into_any_element()
    }

    /// A line of explanation between rows.
    pub fn note(&self, text: impl Into<SharedString>) -> AnyElement {
        div()
            .py(px(12.0))
            .text_size(crate::layout::font(13.0))
            .text_color(self.palette.fg2)
            .child(text.into())
            .into_any_element()
    }

    /// A setting: its name and what it does on the left, its control on the right.
    pub fn row(
        &self,
        label: impl Into<SharedString>,
        hint: Option<&str>,
        control: AnyElement,
    ) -> AnyElement {
        let compact = self.compact;
        div()
            .flex()
            .when(compact, |row| row.flex_col())
            .when(!compact, |row| row.items_center())
            .gap(px(if compact { 8.0 } else { 20.0 }))
            .py(px(12.0))
            .border_b_1()
            .border_color(self.palette.line)
            .child(
                div()
                    .when(!compact, |cell| cell.flex_1())
                    .min_w(px(0.0))
                    .child(label.into())
                    .children(hint.map(|hint| {
                        div()
                            .mt(px(4.0))
                            .text_size(crate::layout::font(12.0))
                            .text_color(self.palette.fg2)
                            .child(SharedString::from(hint.to_owned()))
                    })),
            )
            .child(div().flex_none().max_w_full().child(control))
            .into_any_element()
    }

    /// A switch that flips one setting.
    pub fn toggle(&self, id: &'static str, on: bool, flip: fn(&mut Config)) -> AnyElement {
        let store = self.store.clone();
        switch(id, on, self.palette, move |cx| {
            store.update(cx, |store, cx| store.change_settings(flip, cx));
        })
    }

    /// A menu of `options` that calls `on_pick` with the chosen one.
    ///
    /// The button shows the label of `current`, or `fallback` when the current
    /// value is not among the options.
    pub fn pick<T: Clone + PartialEq + 'static>(
        &self,
        id: impl Into<ElementId>,
        options: Vec<(T, SharedString)>,
        current: Option<&T>,
        fallback: impl Into<SharedString>,
        on_pick: impl Fn(T, &mut App) + Clone + 'static,
        cx: &mut App,
    ) -> AnyElement {
        let label = current
            .and_then(|current| options.iter().find(|option| &option.0 == current))
            .map_or_else(|| fallback.into(), |option| option.1.clone());
        let current = current.cloned();
        select(
            id,
            label,
            MENU_WIDTH,
            self.palette,
            cx,
            move |mut menu, _, _| {
                for (value, name) in options.clone() {
                    let on_pick = on_pick.clone();
                    let checked = current.as_ref() == Some(&value);
                    menu = menu.item(
                        PopupMenuItem::new(name)
                            .checked(checked)
                            .on_click(move |_, _, cx| on_pick(value.clone(), cx)),
                    );
                }
                menu
            },
        )
    }

    /// A menu of `options` that stores the chosen one with `apply`.
    pub fn choice<T: Clone + PartialEq + 'static>(
        &self,
        id: impl Into<ElementId>,
        options: &[(T, &str)],
        current: &T,
        fallback: impl Into<SharedString>,
        apply: impl Fn(&mut Config, T) + Clone + 'static,
        cx: &mut App,
    ) -> AnyElement {
        let store = self.store.clone();
        let options = options
            .iter()
            .map(|(value, name)| (value.clone(), SharedString::from((*name).to_owned())))
            .collect();
        self.pick(
            id,
            options,
            Some(current),
            fallback,
            move |value, cx| {
                let apply = apply.clone();
                store.update(cx, |store, cx| {
                    store.change_settings(|config| apply(config, value), cx);
                });
            },
            cx,
        )
    }

    /// A value between a button that lowers it and one that raises it.
    ///
    /// `step` gets -1 or 1 and moves the setting one notch that way; values
    /// past the ends are clamped when the settings are normalized.
    pub fn stepper(
        &self,
        id: impl Into<ElementId>,
        value: impl Into<SharedString>,
        step: impl Fn(&mut Config, f32) + Clone + 'static,
    ) -> AnyElement {
        let store = self.store.clone();
        self.nudge(id, value, move |direction, cx| {
            let step = step.clone();
            store.update(cx, |store, cx| {
                store.change_settings(|config| step(config, direction), cx);
            });
        })
    }

    /// A value between two buttons that call `on_step` with -1 and 1.
    pub fn nudge(
        &self,
        id: impl Into<ElementId>,
        value: impl Into<SharedString>,
        on_step: impl Fn(f32, &mut App) + Clone + 'static,
    ) -> AnyElement {
        let palette = self.palette;
        let button = |name: &'static str, glyph: Icon, direction: f32| {
            let on_step = on_step.clone();
            div()
                .id(name)
                .size(px(CONTROL_HEIGHT))
                .flex()
                .flex_none()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .bg(palette.bg3)
                .cursor_pointer()
                .hover(|style| style.bg(palette.bg4))
                .child(icon(glyph, 14.0, palette.fg))
                .on_click(move |_, _, cx| on_step(direction, cx))
        };
        div()
            .id(id)
            .flex()
            .items_center()
            .gap(px(8.0))
            .child(button("lower", Icon::CaretDown, -1.0))
            .child(
                div()
                    .w(px(STEPPER_VALUE_WIDTH))
                    .flex()
                    .justify_center()
                    .child(value.into()),
            )
            .child(button("raise", Icon::CaretUp, 1.0))
            .into_any_element()
    }

    /// A button with an optional icon; a disabled one is dimmed and does nothing.
    pub fn button(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        glyph: Option<Icon>,
        enabled: bool,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> AnyElement {
        self.button_base(id, label, glyph, enabled, on_click)
            .into_any_element()
    }

    fn button_base(
        &self,
        id: impl Into<ElementId>,
        label: impl Into<SharedString>,
        glyph: Option<Icon>,
        enabled: bool,
        on_click: impl Fn(&mut Window, &mut App) + 'static,
    ) -> gpui::Stateful<gpui::Div> {
        let palette = self.palette;
        let color = if enabled { palette.fg } else { palette.fg3 };
        div()
            .id(id)
            .h(px(CONTROL_HEIGHT))
            .px(px(BUTTON_PAD_X))
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.0))
            .rounded(px(8.0))
            .bg(palette.bg3)
            .text_color(color)
            .when(enabled, |button| {
                button.cursor_pointer().hover(|style| style.bg(palette.bg4))
            })
            .children(glyph.map(|glyph| icon(glyph, 16.0, color)))
            .child(label.into())
            .on_click(move |_, window, cx| {
                if enabled {
                    on_click(window, cx);
                }
            })
    }

    /// Controls side by side.
    pub fn cluster(&self, controls: Vec<AnyElement>) -> AnyElement {
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.0))
            .children(controls)
            .into_any_element()
    }
}

/// Asks for one file or folder and hands the answer to `apply` on the store.
fn prompt_path(
    store: &Entity<Store>,
    options: gpui::PathPromptOptions,
    cx: &mut App,
    apply: impl FnOnce(&mut Store, std::path::PathBuf, &mut gpui::Context<Store>) + 'static,
) {
    let selection = cx.prompt_for_paths(options);
    let store = store.clone();
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = selection.await
            && let Some(path) = paths.into_iter().next()
        {
            store.update(cx, |store, cx| apply(store, path, cx));
        }
    })
    .detach();
}

/// `value` with one decimal and its unit, as "+3.0 dB".
fn signed(value: f32, unit: &str) -> String {
    format!("{value:+.1} {unit}")
}
