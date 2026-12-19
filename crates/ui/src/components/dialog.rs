//! Modal dialogs: a dimmed backdrop over the window with one card on it.
//!
//! The window has no component root, so dialogs live in a [`DialogHost`]
//! global that the app view draws on top of everything. [`open`] shows a
//! view, [`close`] removes it; Escape closes the built-in dialogs.

// Rust guideline compliant 2026-10-09

use std::rc::Rc;

use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, Div, ElementId, Entity, FocusHandle,
    FontWeight, Global, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Render, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _, Window,
    component::input::{Input, InputEvent, InputState},
    div, px,
};

use crate::{
    components::controls::{WEIGHT_HEADING, h2},
    theme::{Palette, palette},
    tokens::{RADIUS, RADIUS_CARD, TEXT, TEXT_SMALL},
};

/// Width of a dialog card.
pub const DIALOG_WIDTH: f32 = 440.0;
/// Height of a dialog button and a text field.
const CONTROL: f32 = 40.0;
/// Opacity of the backdrop.
const BACKDROP: f32 = 0.4;

/// The dialog showing, if any.
#[derive(Default)]
pub struct DialogHost {
    view: Option<AnyView>,
}

impl std::fmt::Debug for DialogHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DialogHost")
            .field("open", &self.view.is_some())
            .finish()
    }
}

impl Global for DialogHost {}

/// Shows `view` as the dialog, replacing any other.
pub fn open<V: Render>(view: Entity<V>, cx: &mut App) {
    cx.set_global(DialogHost {
        view: Some(view.into()),
    });
    cx.refresh_windows();
}

/// Removes the dialog.
pub fn close(cx: &mut App) {
    cx.set_global(DialogHost::default());
    cx.refresh_windows();
}

/// Whether a dialog is showing.
#[must_use]
pub fn is_open(cx: &App) -> bool {
    cx.try_global::<DialogHost>()
        .is_some_and(|host| host.view.is_some())
}

/// The backdrop and dialog to draw over the window, when one is open.
pub fn overlay(cx: &App) -> Option<AnyElement> {
    let view = cx.try_global::<DialogHost>()?.view.clone()?;
    Some(
        div()
            .id("dialog-backdrop")
            .absolute()
            .inset_0()
            .occlude()
            .bg(gpui::black().alpha(BACKDROP))
            .flex()
            .items_center()
            .justify_center()
            .child(view)
            .into_any_element(),
    )
}

/// Closes the dialog when Escape is pressed inside it.
pub fn escape_closes(event: &KeyDownEvent, _: &mut Window, cx: &mut App) {
    if event.keystroke.key == "escape" {
        cx.stop_propagation();
        close(cx);
    }
}

/// The card every dialog sits in: title, body and buttons on the right.
pub fn card(
    title: impl Into<SharedString>,
    body: impl IntoElement,
    buttons: Vec<AnyElement>,
    palette: &Palette,
) -> Div {
    div()
        .w(px(DIALOG_WIDTH))
        .max_w_full()
        .flex()
        .flex_col()
        .gap(px(18.0))
        .p(px(24.0))
        .rounded(px(RADIUS_CARD))
        .bg(palette.bg2)
        .border_1()
        .border_color(palette.line)
        .shadow_lg()
        .text_color(palette.fg)
        .child(h2(title))
        .child(body)
        .child(div().flex().justify_end().gap(px(10.0)).children(buttons))
}

/// What a dialog button does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tone {
    /// The confirming action, in the accent.
    Primary,
    /// Cancel and other quiet actions.
    Quiet,
    /// An action that destroys something.
    Danger,
}

/// A dialog button.
pub fn button(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    tone: Tone,
    palette: &Palette,
) -> Stateful<Div> {
    let (bg, fg) = match tone {
        Tone::Primary => (palette.accent, palette.on_accent),
        Tone::Quiet => (palette.bg3, palette.fg),
        Tone::Danger => (palette.err, palette.on_accent),
    };
    let hover = if tone == Tone::Quiet {
        palette.bg4
    } else {
        bg.alpha(0.88)
    };
    div()
        .id(id)
        .h(px(CONTROL))
        .px(px(18.0))
        .flex()
        .items_center()
        .rounded_full()
        .bg(bg)
        .text_color(fg)
        .text_size(crate::layout::font(TEXT))
        .font_weight(WEIGHT_HEADING)
        .cursor_pointer()
        .hover(move |style| style.bg(hover))
        .child(label.into())
}

/// A labeled single-line text field.
pub fn field(label: impl Into<SharedString>, input: &Entity<InputState>, palette: &Palette) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(6.0))
        .child(
            div()
                .text_size(crate::layout::font(TEXT_SMALL))
                .font_weight(FontWeight::MEDIUM)
                .text_color(palette.fg2)
                .child(label.into()),
        )
        .child(
            div()
                .h(px(CONTROL))
                .px(px(12.0))
                .flex()
                .items_center()
                .rounded(px(RADIUS))
                .bg(palette.bg3)
                .border_1()
                .border_color(palette.line)
                .child(Input::new(input).appearance(false)),
        )
}

/// Called with the entered name and description.
pub type OnSubmit = Rc<dyn Fn(String, String, &mut Window, &mut App)>;

/// What a [`PromptDialog`] asks for.
pub struct Prompt {
    /// Dialog title, such as "New playlist".
    pub title: SharedString,
    /// Label of the confirming button.
    pub confirm: SharedString,
    /// The name filled in when it opens.
    pub name: String,
    /// The description filled in, or `None` to ask for no description.
    pub description: Option<String>,
    /// Receives the trimmed name and description; blank names are refused.
    pub on_submit: OnSubmit,
}

impl std::fmt::Debug for Prompt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Prompt")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

/// A dialog asking for a name and, optionally, a description.
pub struct PromptDialog {
    title: SharedString,
    confirm: SharedString,
    name: Entity<InputState>,
    description: Option<Entity<InputState>>,
    on_submit: OnSubmit,
    focus: FocusHandle,
}

impl std::fmt::Debug for PromptDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PromptDialog")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl PromptDialog {
    /// Opens a dialog for `prompt` with the name field focused.
    pub fn open(prompt: Prompt, window: &mut Window, cx: &mut App) {
        let dialog = cx.new(|cx| Self::new(prompt, window, cx));
        open(dialog, cx);
    }

    fn new(prompt: Prompt, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Name")
                .default_value(prompt.name)
        });
        let description = prompt.description.map(|text| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Optional")
                    .default_value(text)
            })
        });
        for input in std::iter::once(&name).chain(description.as_ref()) {
            cx.subscribe_in(input, window, |this, _, event: &InputEvent, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(window, cx);
                }
            })
            .detach();
        }
        name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });
        Self {
            title: prompt.title,
            confirm: prompt.confirm,
            name,
            description,
            on_submit: prompt.on_submit,
            focus: cx.focus_handle(),
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let description = self
            .description
            .as_ref()
            .map(|input| input.read(cx).value().trim().to_owned())
            .unwrap_or_default();
        close(cx);
        (self.on_submit)(name, description, window, cx);
    }
}

impl Render for PromptDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let body = div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(field("Name", &self.name, &palette))
            .children(
                self.description
                    .as_ref()
                    .map(|input| field("Description", input, &palette)),
            );
        let buttons = vec![
            button("dialog-cancel", "Cancel", Tone::Quiet, &palette)
                .on_click(|_, _, cx| close(cx))
                .into_any_element(),
            button(
                "dialog-confirm",
                self.confirm.clone(),
                Tone::Primary,
                &palette,
            )
            .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
            .into_any_element(),
        ];
        div()
            .track_focus(&self.focus)
            .on_key_down(escape_closes)
            .child(card(self.title.clone(), body, buttons, &palette))
    }
}

/// Called when the user confirms.
pub type OnConfirm = Rc<dyn Fn(&mut Window, &mut App)>;

/// A yes-or-no question before an action.
pub struct ConfirmDialog {
    title: SharedString,
    message: SharedString,
    confirm: SharedString,
    tone: Tone,
    on_confirm: OnConfirm,
    focus: FocusHandle,
}

impl std::fmt::Debug for ConfirmDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ConfirmDialog")
            .field("title", &self.title)
            .finish_non_exhaustive()
    }
}

impl ConfirmDialog {
    /// Asks `title`, explaining with `message`; `confirm` labels the action.
    pub fn open(
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        confirm: impl Into<SharedString>,
        tone: Tone,
        on_confirm: OnConfirm,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog = cx.new(|cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Self {
                title: title.into(),
                message: message.into(),
                confirm: confirm.into(),
                tone,
                on_confirm,
                focus,
            }
        });
        open(dialog, cx);
    }
}

impl Render for ConfirmDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let on_confirm = Rc::clone(&self.on_confirm);
        let buttons = vec![
            button("dialog-cancel", "Cancel", Tone::Quiet, &palette)
                .on_click(|_, _, cx| close(cx))
                .into_any_element(),
            button("dialog-confirm", self.confirm.clone(), self.tone, &palette)
                .on_click(move |_, window, cx| {
                    close(cx);
                    on_confirm(window, cx);
                })
                .into_any_element(),
        ];
        let on_enter = Rc::clone(&self.on_confirm);
        div()
            .track_focus(&self.focus)
            .on_key_down(move |event, window, cx| {
                if event.keystroke.key == "enter" {
                    close(cx);
                    on_enter(window, cx);
                } else {
                    escape_closes(event, window, cx);
                }
            })
            .child(card(
                self.title.clone(),
                div().text_color(palette.fg2).child(self.message.clone()),
                buttons,
                &palette,
            ))
    }
}
