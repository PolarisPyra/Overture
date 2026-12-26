//! Lightweight single-line text input built directly on GPUI's `EntityInputHandler`.

use std::fmt;
use std::ops::Range;
use std::time::Duration;

use gpui::{
    App, Bounds, ClipboardItem, Context, CursorStyle, Element, ElementId, ElementInputHandler,
    Entity, EntityInputHandler, EventEmitter, FocusHandle, Focusable, GlobalElementId, Hsla,
    InspectorElementId, InteractiveElement as _, IntoElement, KeyBinding, LayoutId, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, PaintQuad, ParentElement as _, Pixels, Point,
    Refineable as _, Render, Role, ShapedLine, SharedString, StatefulInteractiveElement as _,
    Style, StyleRefinement, Styled, Subscription, Task, TextAlign, TextRun, UTF16Selection,
    UnderlineStyle, Window, actions, div, fill, point, prelude::FluentBuilder as _, px, size,
};

use crate::theme::palette;

const KEY_CONTEXT: &str = "OvertureInput";
const BLINK_INTERVAL: Duration = Duration::from_millis(530);
const CARET_WIDTH: f32 = 1.5;

actions!(
    overture_input,
    [
        Backspace,
        Delete,
        DeleteWordBackward,
        DeleteWordForward,
        DeleteToBeginningOfLine,
        DeleteToEndOfLine,
        Left,
        Right,
        SelectLeft,
        SelectRight,
        MoveWordLeft,
        MoveWordRight,
        SelectWordLeft,
        SelectWordRight,
        Home,
        End,
        SelectToBeginning,
        SelectToEnd,
        SelectAll,
        Copy,
        Cut,
        Paste,
        Enter,
        SecondaryEnter,
    ]
);

/// Registers keybindings for [`Input`].
pub fn init(cx: &mut App) {
    let mut bindings = vec![
        KeyBinding::new("backspace", Backspace, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-backspace", Backspace, Some(KEY_CONTEXT)),
        KeyBinding::new("delete", Delete, Some(KEY_CONTEXT)),
        KeyBinding::new("left", Left, Some(KEY_CONTEXT)),
        KeyBinding::new("right", Right, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-left", SelectLeft, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-right", SelectRight, Some(KEY_CONTEXT)),
        KeyBinding::new("home", Home, Some(KEY_CONTEXT)),
        KeyBinding::new("end", End, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-home", SelectToBeginning, Some(KEY_CONTEXT)),
        KeyBinding::new("shift-end", SelectToEnd, Some(KEY_CONTEXT)),
        KeyBinding::new("enter", Enter, Some(KEY_CONTEXT)),
    ];

    if cfg!(target_os = "macos") {
        bindings.extend([
            KeyBinding::new("cmd-a", SelectAll, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-c", Copy, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-x", Cut, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-v", Paste, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-enter", SecondaryEnter, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-backspace", DeleteWordBackward, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-delete", DeleteWordForward, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-backspace", DeleteToBeginningOfLine, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-u", DeleteToBeginningOfLine, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-k", DeleteToEndOfLine, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-w", DeleteWordBackward, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-left", MoveWordLeft, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-right", MoveWordRight, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-shift-left", SelectWordLeft, Some(KEY_CONTEXT)),
            KeyBinding::new("alt-shift-right", SelectWordRight, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-left", Home, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-right", End, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-a", Home, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-e", End, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-shift-left", SelectToBeginning, Some(KEY_CONTEXT)),
            KeyBinding::new("cmd-shift-right", SelectToEnd, Some(KEY_CONTEXT)),
        ]);
    } else {
        bindings.extend([
            KeyBinding::new("ctrl-a", SelectAll, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-c", Copy, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-x", Cut, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-v", Paste, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-enter", SecondaryEnter, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-backspace", DeleteWordBackward, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-delete", DeleteWordForward, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-left", MoveWordLeft, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-right", MoveWordRight, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-shift-left", SelectWordLeft, Some(KEY_CONTEXT)),
            KeyBinding::new("ctrl-shift-right", SelectWordRight, Some(KEY_CONTEXT)),
        ]);
    }

    cx.bind_keys(bindings);
}

/// Events emitted by [`InputState`].
#[derive(Clone, Debug)]
pub enum InputEvent {
    /// The input text changed.
    Change,
    /// The input gained keyboard focus.
    Focus,
    /// The input lost keyboard focus.
    Blur,
    /// Enter was pressed while focused.
    PressEnter {
        /// `true` when the secondary modifier (Cmd/Ctrl) was held.
        secondary: bool,
    },
}

/// Persistent state for a single-line [`Input`].
pub struct InputState {
    focus_handle: FocusHandle,
    value: String,
    placeholder: SharedString,
    /// Selected byte range in `value`.
    selected_range: Range<usize>,
    /// Whether the active cursor sits at `selected_range.start` instead of `end`.
    selection_reversed: bool,
    /// Active IME composition byte range in `value`.
    marked_range: Option<Range<usize>>,
    /// Horizontal scroll offset in pixels so the caret stays inside the viewport.
    scroll_x: Pixels,
    /// Most recently painted line + bounds for hit testing and IME geometry.
    last_layout: Option<ShapedLine>,
    last_bounds: Option<Bounds<Pixels>>,
    /// True while dragging a mouse selection.
    is_selecting: bool,
    /// Current caret visibility for blink animation.
    caret_visible: bool,
    _blink_task: Option<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl fmt::Debug for InputState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("InputState")
            .field("value", &self.value)
            .field("placeholder", &self.placeholder)
            .field("selected_range", &self.selected_range)
            .finish_non_exhaustive()
    }
}

impl Focusable for InputState {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl EventEmitter<InputEvent> for InputState {}

impl InputState {
    /// Creates an empty single-line input state bound to `window`.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus_handle = cx.focus_handle();
        let on_focus = cx.on_focus(&focus_handle, window, |this, window, cx| {
            this.start_blink(window, cx);
            cx.emit(InputEvent::Focus);
            cx.notify();
        });
        let on_blur = cx.on_blur(&focus_handle, window, |this, _window, cx| {
            this.is_selecting = false;
            this.marked_range = None;
            this.caret_visible = false;
            this._blink_task = None;
            cx.emit(InputEvent::Blur);
            cx.notify();
        });

        Self {
            focus_handle,
            value: String::new(),
            placeholder: SharedString::default(),
            selected_range: 0..0,
            selection_reversed: false,
            marked_range: None,
            scroll_x: px(0.0),
            last_layout: None,
            last_bounds: None,
            is_selecting: false,
            caret_visible: true,
            _blink_task: None,
            _subscriptions: vec![on_focus, on_blur],
        }
    }

    /// Sets the placeholder text shown when the input is empty.
    #[must_use]
    pub fn placeholder(mut self, placeholder: impl Into<SharedString>) -> Self {
        self.placeholder = placeholder.into();
        self
    }

    /// Sets the initial value without emitting [`InputEvent::Change`].
    #[must_use]
    pub fn default_value(mut self, value: impl Into<SharedString>) -> Self {
        let sanitized = sanitize_single_line(&value.into());
        let len = sanitized.len();
        self.value = sanitized;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self
    }

    /// Returns the current text value.
    pub fn value(&self) -> &str {
        &self.value
    }

    /// Replaces the current text value and moves the caret to the end.
    pub fn set_value(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let sanitized = sanitize_single_line(&value.into());
        if self.value == sanitized {
            return;
        }
        let len = sanitized.len();
        self.value = sanitized;
        self.selected_range = len..len;
        self.selection_reversed = false;
        self.marked_range = None;
        self.scroll_x = px(0.0);
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    /// Focuses this input in `window`.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        window.focus(&self.focus_handle, cx);
    }

    /// Selects the entire current text.
    pub fn select_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_range = 0..self.value.len();
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    /// Clears the text value.
    pub fn clear(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_value("", window, cx);
    }

    fn start_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.caret_visible = true;
        if cx.reduce_motion() {
            self._blink_task = None;
            return;
        }
        self._blink_task = Some(cx.spawn_in(window, async move |this, cx| {
            loop {
                cx.background_executor().timer(BLINK_INTERVAL).await;
                let keep_going = this.update(cx, |state, cx| {
                    state.caret_visible = !state.caret_visible;
                    cx.notify();
                });
                if keep_going.is_err() {
                    break;
                }
            }
        }));
    }

    fn reset_blink(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.focus_handle.is_focused(window) {
            self.start_blink(window, cx);
        }
    }

    fn cursor_offset(&self) -> usize {
        if self.selection_reversed {
            self.selected_range.start
        } else {
            self.selected_range.end
        }
    }

    fn move_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offset = clamp_boundary(&self.value, offset);
        self.selected_range = offset..offset;
        self.selection_reversed = false;
        self.reset_blink(window, cx);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn select_to(&mut self, offset: usize, window: &mut Window, cx: &mut Context<Self>) {
        let offset = clamp_boundary(&self.value, offset);
        if self.selection_reversed {
            self.selected_range.start = offset;
        } else {
            self.selected_range.end = offset;
        }
        if self.selected_range.end < self.selected_range.start {
            self.selection_reversed = !self.selection_reversed;
            self.selected_range = self.selected_range.end..self.selected_range.start;
        }
        self.reset_blink(window, cx);
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn previous_boundary(&self, offset: usize) -> usize {
        let offset = clamp_boundary(&self.value, offset);
        self.value[..offset]
            .char_indices()
            .next_back()
            .map_or(0, |(idx, _)| idx)
    }

    fn next_boundary(&self, offset: usize) -> usize {
        let offset = clamp_boundary(&self.value, offset);
        self.value[offset..]
            .chars()
            .next()
            .map_or(self.value.len(), |ch| offset + ch.len_utf8())
    }

    fn previous_word_boundary(&self, offset: usize) -> usize {
        let offset = clamp_boundary(&self.value, offset);
        let prefix = &self.value[..offset];
        let mut iter = prefix.char_indices().rev().peekable();
        while let Some(&(_, ch)) = iter.peek() {
            if !ch.is_whitespace() {
                break;
            }
            iter.next();
        }
        let Some((last_idx, first_ch)) = iter.next() else {
            return 0;
        };
        let is_word = is_word_char(first_ch);
        let mut boundary = last_idx;
        for (idx, ch) in iter {
            if ch.is_whitespace() || is_word_char(ch) != is_word {
                break;
            }
            boundary = idx;
        }
        boundary
    }

    fn next_word_boundary(&self, offset: usize) -> usize {
        let offset = clamp_boundary(&self.value, offset);
        let suffix = &self.value[offset..];
        let mut iter = suffix.char_indices().peekable();
        while let Some(&(_, ch)) = iter.peek() {
            if !ch.is_whitespace() {
                break;
            }
            iter.next();
        }
        let Some((_, first_ch)) = iter.next() else {
            return self.value.len();
        };
        let is_word = is_word_char(first_ch);
        for (idx, ch) in iter {
            if ch.is_whitespace() || is_word_char(ch) != is_word {
                return offset + idx;
            }
        }
        self.value.len()
    }

    fn word_range_at(&self, offset: usize) -> Range<usize> {
        let offset = clamp_boundary(&self.value, offset);
        if self.value.is_empty() {
            return 0..0;
        }
        let probe = if offset < self.value.len() {
            offset
        } else {
            self.previous_boundary(offset)
        };
        let Some(ch) = self.value[probe..].chars().next() else {
            return offset..offset;
        };
        let kind = char_class(ch);
        let mut start = probe;
        for (idx, c) in self.value[..probe].char_indices().rev() {
            if char_class(c) != kind {
                break;
            }
            start = idx;
        }
        let mut end = probe + ch.len_utf8();
        for (idx, c) in self.value[end..].char_indices() {
            if char_class(c) != kind {
                return start..(end + idx);
            }
        }
        end = self.value.len();
        start..end
    }

    fn index_for_mouse_position(&self, position: Point<Pixels>) -> usize {
        if self.value.is_empty() {
            return 0;
        }
        let (Some(bounds), Some(line)) = (self.last_bounds, self.last_layout.as_ref()) else {
            return 0;
        };
        let x = position.x - bounds.left() + self.scroll_x;
        clamp_boundary(&self.value, line.closest_index_for_x(x))
    }

    fn replace_utf8_range(
        &mut self,
        range: Range<usize>,
        replacement: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let start = clamp_boundary(&self.value, range.start);
        let end = clamp_boundary(&self.value, range.end.max(start));
        let sanitized = sanitize_single_line(replacement);
        self.value.replace_range(start..end, &sanitized);
        let cursor = start + sanitized.len();
        self.selected_range = cursor..cursor;
        self.selection_reversed = false;
        self.marked_range = None;
        self.reset_blink(window, cx);
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    fn offset_to_utf16(&self, offset: usize) -> usize {
        let offset = clamp_boundary(&self.value, offset);
        self.value[..offset].encode_utf16().count()
    }

    fn range_to_utf16(&self, range: &Range<usize>) -> Range<usize> {
        let start = self.offset_to_utf16(range.start);
        let end = self.offset_to_utf16(range.end);
        start.min(end)..start.max(end)
    }

    fn range_from_utf16(&self, range: &Range<usize>) -> Range<usize> {
        range_from_utf16_in(&self.value, range)
    }

    fn on_mouse_down(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        window.prevent_default();
        cx.stop_propagation();
        window.focus(&self.focus_handle, cx);
        let idx = self.index_for_mouse_position(event.position);
        if event.modifiers.shift {
            self.is_selecting = true;
            self.select_to(idx, window, cx);
        } else {
            match event.click_count {
                2 => {
                    self.is_selecting = false;
                    self.selected_range = self.word_range_at(idx);
                    self.selection_reversed = false;
                    self.reset_blink(window, cx);
                    window.notify_text_selection_changed(&self.focus_handle);
                    cx.notify();
                }
                count if count >= 3 => {
                    self.is_selecting = false;
                    self.select_all(window, cx);
                }
                _ => {
                    self.is_selecting = true;
                    self.move_to(idx, window, cx);
                }
            }
        }
    }

    fn on_mouse_move(
        &mut self,
        event: &MouseMoveEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.is_selecting {
            if event.pressed_button != Some(MouseButton::Left) {
                self.is_selecting = false;
                return;
            }
            let idx = self.index_for_mouse_position(event.position);
            self.select_to(idx, window, cx);
        }
    }

    fn on_mouse_up(&mut self, _: &MouseUpEvent, _window: &mut Window, _cx: &mut Context<Self>) {
        self.is_selecting = false;
    }

    fn on_backspace(&mut self, _: &Backspace, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let prev = self.previous_boundary(self.cursor_offset());
            if prev == self.cursor_offset() {
                return;
            }
            self.replace_utf8_range(prev..self.cursor_offset(), "", window, cx);
        } else {
            self.replace_utf8_range(self.selected_range.clone(), "", window, cx);
        }
    }

    fn on_delete(&mut self, _: &Delete, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            let next = self.next_boundary(self.cursor_offset());
            if next == self.cursor_offset() {
                return;
            }
            self.replace_utf8_range(self.cursor_offset()..next, "", window, cx);
        } else {
            self.replace_utf8_range(self.selected_range.clone(), "", window, cx);
        }
    }

    fn on_delete_word_backward(
        &mut self,
        _: &DeleteWordBackward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let prev = self.previous_word_boundary(self.cursor_offset());
            if prev < self.cursor_offset() {
                self.replace_utf8_range(prev..self.cursor_offset(), "", window, cx);
            }
        } else {
            self.replace_utf8_range(self.selected_range.clone(), "", window, cx);
        }
    }

    fn on_delete_word_forward(
        &mut self,
        _: &DeleteWordForward,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.selected_range.is_empty() {
            let next = self.next_word_boundary(self.cursor_offset());
            if next > self.cursor_offset() {
                self.replace_utf8_range(self.cursor_offset()..next, "", window, cx);
            }
        } else {
            self.replace_utf8_range(self.selected_range.clone(), "", window, cx);
        }
    }

    fn on_delete_to_beginning(
        &mut self,
        _: &DeleteToBeginningOfLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.cursor_offset();
        if cursor > 0 {
            self.replace_utf8_range(0..cursor, "", window, cx);
        }
    }

    fn on_delete_to_end(
        &mut self,
        _: &DeleteToEndOfLine,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let cursor = self.cursor_offset();
        if cursor < self.value.len() {
            self.replace_utf8_range(cursor..self.value.len(), "", window, cx);
        }
    }

    fn on_left(&mut self, _: &Left, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.previous_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.start, window, cx);
        }
    }

    fn on_right(&mut self, _: &Right, window: &mut Window, cx: &mut Context<Self>) {
        if self.selected_range.is_empty() {
            self.move_to(self.next_boundary(self.cursor_offset()), window, cx);
        } else {
            self.move_to(self.selected_range.end, window, cx);
        }
    }

    fn on_select_left(&mut self, _: &SelectLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.previous_boundary(self.cursor_offset()), window, cx);
    }

    fn on_select_right(&mut self, _: &SelectRight, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.next_boundary(self.cursor_offset()), window, cx);
    }

    fn on_move_word_left(&mut self, _: &MoveWordLeft, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(
            self.previous_word_boundary(self.cursor_offset()),
            window,
            cx,
        );
    }

    fn on_move_word_right(
        &mut self,
        _: &MoveWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_to(self.next_word_boundary(self.cursor_offset()), window, cx);
    }

    fn on_select_word_left(
        &mut self,
        _: &SelectWordLeft,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(
            self.previous_word_boundary(self.cursor_offset()),
            window,
            cx,
        );
    }

    fn on_select_word_right(
        &mut self,
        _: &SelectWordRight,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(self.next_word_boundary(self.cursor_offset()), window, cx);
    }

    fn on_home(&mut self, _: &Home, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(0, window, cx);
    }

    fn on_end(&mut self, _: &End, window: &mut Window, cx: &mut Context<Self>) {
        self.move_to(self.value.len(), window, cx);
    }

    fn on_select_to_beginning(
        &mut self,
        _: &SelectToBeginning,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select_to(0, window, cx);
    }

    fn on_select_to_end(&mut self, _: &SelectToEnd, window: &mut Window, cx: &mut Context<Self>) {
        self.select_to(self.value.len(), window, cx);
    }

    fn on_select_all(&mut self, _: &SelectAll, window: &mut Window, cx: &mut Context<Self>) {
        self.select_all(window, cx);
    }

    fn on_copy(&mut self, _: &Copy, _window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.value[self.selected_range.clone()].to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn on_cut(&mut self, _: &Cut, window: &mut Window, cx: &mut Context<Self>) {
        if !self.selected_range.is_empty() {
            let text = self.value[self.selected_range.clone()].to_owned();
            cx.write_to_clipboard(ClipboardItem::new_string(text));
            self.replace_utf8_range(self.selected_range.clone(), "", window, cx);
        }
    }

    fn on_paste(&mut self, _: &Paste, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
            self.replace_utf8_range(self.selected_range.clone(), &text, window, cx);
        }
    }

    fn on_enter(&mut self, _: &Enter, _window: &mut Window, cx: &mut Context<Self>) {
        cx.emit(InputEvent::PressEnter { secondary: false });
    }

    fn on_secondary_enter(
        &mut self,
        _: &SecondaryEnter,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.emit(InputEvent::PressEnter { secondary: true });
    }
}

impl EntityInputHandler for InputState {
    fn text_for_range(
        &mut self,
        range_utf16: Range<usize>,
        adjusted_range: &mut Option<Range<usize>>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<String> {
        let range = self.range_from_utf16(&range_utf16);
        adjusted_range.replace(self.range_to_utf16(&range));
        Some(self.value[range].to_owned())
    }

    fn selected_text_range(
        &mut self,
        _ignore_disabled_input: bool,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.range_to_utf16(&self.selected_range),
            reversed: self.selection_reversed,
        })
    }

    fn marked_text_range(
        &self,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Range<usize>> {
        self.marked_range
            .as_ref()
            .map(|range| self.range_to_utf16(range))
    }

    fn unmark_text(&mut self, _window: &mut Window, _cx: &mut Context<Self>) {
        self.marked_range = None;
    }

    fn replace_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        self.replace_utf8_range(range, new_text, window, cx);
    }

    fn replace_and_mark_text_in_range(
        &mut self,
        range_utf16: Option<Range<usize>>,
        new_text: &str,
        new_selected_range_utf16: Option<Range<usize>>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let range = range_utf16
            .as_ref()
            .map(|r| self.range_from_utf16(r))
            .or_else(|| self.marked_range.clone())
            .unwrap_or_else(|| self.selected_range.clone());
        let start = clamp_boundary(&self.value, range.start);
        let end = clamp_boundary(&self.value, range.end.max(start));
        let sanitized = sanitize_single_line(new_text);

        self.value.replace_range(start..end, &sanitized);
        if sanitized.is_empty() {
            self.marked_range = None;
        } else {
            self.marked_range = Some(start..(start + sanitized.len()));
        }
        self.selected_range = new_selected_range_utf16
            .as_ref()
            .map(|r| range_from_utf16_in(&sanitized, r))
            .map(|r| (r.start + start)..(r.end + start))
            .map(|r| clamp_boundary(&self.value, r.start)..clamp_boundary(&self.value, r.end))
            .unwrap_or_else(|| {
                let cursor = start + sanitized.len();
                cursor..cursor
            });
        self.selection_reversed = false;
        self.reset_blink(window, cx);
        window.notify_text_input_changed(&self.focus_handle);
        cx.emit(InputEvent::Change);
        cx.notify();
    }

    fn bounds_for_range(
        &mut self,
        range_utf16: Range<usize>,
        bounds: Bounds<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let line = self.last_layout.as_ref()?;
        let range = self.range_from_utf16(&range_utf16);
        let start_x = line.x_for_index(range.start) - self.scroll_x;
        let end_x = line.x_for_index(range.end) - self.scroll_x;
        Some(Bounds::from_corners(
            point(bounds.left() + start_x, bounds.top()),
            point(bounds.left() + end_x, bounds.bottom()),
        ))
    }

    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _window: &mut Window,
        _cx: &mut Context<Self>,
    ) -> Option<usize> {
        if self.value.is_empty() {
            return Some(0);
        }
        let bounds = self.last_bounds?;
        let line = self.last_layout.as_ref()?;
        let x = point.x - bounds.left() + self.scroll_x;
        let utf8 = clamp_boundary(&self.value, line.closest_index_for_x(x));
        Some(self.offset_to_utf16(utf8))
    }

    fn set_selected_text_range(
        &mut self,
        range_utf16: Range<usize>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_range = self.range_from_utf16(&range_utf16);
        self.selection_reversed = false;
        window.notify_text_selection_changed(&self.focus_handle);
        cx.notify();
    }

    fn text_length_utf16(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<usize> {
        Some(self.value.encode_utf16().count())
    }
}

impl Render for InputState {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        div()
            .key_context(KEY_CONTEXT)
            .track_focus(&self.focus_handle)
            .cursor(CursorStyle::IBeam)
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .h_full()
            .overflow_hidden()
            .on_action(cx.listener(Self::on_backspace))
            .on_action(cx.listener(Self::on_delete))
            .on_action(cx.listener(Self::on_delete_word_backward))
            .on_action(cx.listener(Self::on_delete_word_forward))
            .on_action(cx.listener(Self::on_delete_to_beginning))
            .on_action(cx.listener(Self::on_delete_to_end))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_select_left))
            .on_action(cx.listener(Self::on_select_right))
            .on_action(cx.listener(Self::on_move_word_left))
            .on_action(cx.listener(Self::on_move_word_right))
            .on_action(cx.listener(Self::on_select_word_left))
            .on_action(cx.listener(Self::on_select_word_right))
            .on_action(cx.listener(Self::on_home))
            .on_action(cx.listener(Self::on_end))
            .on_action(cx.listener(Self::on_select_to_beginning))
            .on_action(cx.listener(Self::on_select_to_end))
            .on_action(cx.listener(Self::on_select_all))
            .on_action(cx.listener(Self::on_copy))
            .on_action(cx.listener(Self::on_cut))
            .on_action(cx.listener(Self::on_paste))
            .on_action(cx.listener(Self::on_enter))
            .on_action(cx.listener(Self::on_secondary_enter))
            .on_mouse_down(MouseButton::Left, cx.listener(Self::on_mouse_down))
            .on_mouse_move(cx.listener(Self::on_mouse_move))
            .on_mouse_up(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .on_mouse_up_out(MouseButton::Left, cx.listener(Self::on_mouse_up))
            .child(TextInputElement {
                input: cx.entity(),
                text_color: palette.fg,
                placeholder_color: palette.fg3,
                selection_bg: palette.accent.alpha(0.28),
                caret_color: palette.fg,
            })
    }
}

/// Visual wrapper element for [`InputState`].
#[derive(gpui::IntoElement)]
pub struct Input {
    state: Entity<InputState>,
    appearance: bool,
    aria_label: Option<SharedString>,
    style: StyleRefinement,
}

impl fmt::Debug for Input {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Input")
            .field("appearance", &self.appearance)
            .field("aria_label", &self.aria_label)
            .finish_non_exhaustive()
    }
}

impl Input {
    /// Creates a new text input bound to `state`.
    pub fn new(state: &Entity<InputState>) -> Self {
        Self {
            state: state.clone(),
            appearance: true,
            aria_label: None,
            style: StyleRefinement::default(),
        }
    }

    /// Toggles the default bordered input chrome. Set to `false` when the caller
    /// provides its own container styling.
    #[must_use]
    pub fn appearance(mut self, appearance: bool) -> Self {
        self.appearance = appearance;
        self
    }

    /// Sets the accessibility label for the text box.
    #[must_use]
    pub fn aria_label(mut self, label: impl Into<SharedString>) -> Self {
        self.aria_label = Some(label.into());
        self
    }
}

impl Styled for Input {
    fn style(&mut self) -> &mut StyleRefinement {
        &mut self.style
    }
}

impl gpui::RenderOnce for Input {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let palette = palette(cx);
        let focused = self.state.read(cx).focus_handle.is_focused(window);
        let mut container = div()
            .id(("input", self.state.entity_id()))
            .role(Role::TextInput)
            .when_some(self.aria_label, |el, label| el.aria_label(label))
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .when(self.appearance, |el| {
                el.px(px(10.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .bg(palette.bg2)
                    .border_1()
                    .border_color(if focused {
                        palette.accent
                    } else {
                        palette.line
                    })
            })
            .child(self.state);
        container.style().refine(&self.style);
        container
    }
}

struct TextInputElement {
    input: Entity<InputState>,
    text_color: Hsla,
    placeholder_color: Hsla,
    selection_bg: Hsla,
    caret_color: Hsla,
}

struct PrepaintState {
    line: ShapedLine,
    scroll_x: Pixels,
    cursor_quad: Option<PaintQuad>,
    selection_quad: Option<PaintQuad>,
}

impl Element for TextInputElement {
    type RequestLayoutState = ();
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, Self::RequestLayoutState) {
        let mut style = Style::default();
        style.size.width = gpui::relative(1.0).into();
        style.size.height = window.line_height().into();
        (window.request_layout(style, [], cx), ())
    }

    fn prepaint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        window: &mut Window,
        cx: &mut App,
    ) -> Self::PrepaintState {
        let state = self.input.read(cx);
        let value = state.value.clone();
        let placeholder = state.placeholder.clone();
        let selected_range = state.selected_range.clone();
        let marked_range = state.marked_range.clone();
        let cursor = state.cursor_offset();
        let focused = state.focus_handle.is_focused(window);
        let caret_visible = state.caret_visible;
        let mut scroll_x = state.scroll_x;

        let text_style = window.text_style();
        let font_size = text_style.font_size.to_pixels(window.rem_size());

        let is_empty = value.is_empty();
        let (display_text, color) = if is_empty {
            (placeholder, self.placeholder_color)
        } else {
            (SharedString::from(value), self.text_color)
        };

        let run = TextRun {
            len: display_text.len(),
            font: text_style.font(),
            color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let runs = if let Some(marked) = marked_range
            && !is_empty
            && marked.start < marked.end
            && marked.end <= display_text.len()
            && display_text.is_char_boundary(marked.start)
            && display_text.is_char_boundary(marked.end)
        {
            let mut list = Vec::with_capacity(3);
            if marked.start > 0 {
                list.push(TextRun {
                    len: marked.start,
                    ..run.clone()
                });
            }
            list.push(TextRun {
                len: marked.end - marked.start,
                underline: Some(UnderlineStyle {
                    color: Some(color),
                    thickness: px(1.0),
                    wavy: false,
                }),
                ..run.clone()
            });
            if marked.end < display_text.len() {
                list.push(TextRun {
                    len: display_text.len() - marked.end,
                    ..run
                });
            }
            list
        } else {
            vec![run]
        };

        let line = window
            .text_system()
            .shape_line(display_text, font_size, &runs, None);

        let caret_x = if self.input.read(cx).value.is_empty() {
            px(0.0)
        } else {
            line.x_for_index(cursor)
        };
        let caret_w = px(CARET_WIDTH);
        let viewport_w = bounds.size.width;
        if viewport_w > px(0.0) {
            if caret_x < scroll_x {
                scroll_x = caret_x;
            } else if caret_x + caret_w > scroll_x + viewport_w {
                scroll_x = (caret_x + caret_w - viewport_w).max(px(0.0));
            }
            let max_scroll = (line.width + caret_w - viewport_w).max(px(0.0));
            scroll_x = scroll_x.clamp(px(0.0), max_scroll);
        } else {
            scroll_x = px(0.0);
        }

        let (selection_quad, cursor_quad) = if focused {
            if selected_range.is_empty() {
                let quad = caret_visible.then(|| {
                    fill(
                        Bounds::new(
                            point(bounds.left() + caret_x - scroll_x, bounds.top()),
                            size(caret_w, bounds.size.height),
                        ),
                        self.caret_color,
                    )
                });
                (None, quad)
            } else {
                let start_x = line.x_for_index(selected_range.start) - scroll_x;
                let end_x = line.x_for_index(selected_range.end) - scroll_x;
                let left = (bounds.left() + start_x).max(bounds.left());
                let right = (bounds.left() + end_x).min(bounds.right());
                let quad = (right > left).then(|| {
                    fill(
                        Bounds::from_corners(
                            point(left, bounds.top()),
                            point(right, bounds.bottom()),
                        ),
                        self.selection_bg,
                    )
                });
                (quad, None)
            }
        } else {
            (None, None)
        };

        PrepaintState {
            line,
            scroll_x,
            cursor_quad,
            selection_quad,
        }
    }

    fn paint(
        &mut self,
        _id: Option<&GlobalElementId>,
        _inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _request_layout: &mut Self::RequestLayoutState,
        prepaint: &mut Self::PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        let focus_handle = self.input.read(cx).focus_handle.clone();
        window.handle_input(
            &focus_handle,
            ElementInputHandler::new(bounds, self.input.clone()),
            cx,
        );

        if let Some(selection) = prepaint.selection_quad.take() {
            window.paint_quad(selection);
        }

        let line_height = window.line_height();
        let origin = point(bounds.left() - prepaint.scroll_x, bounds.top());
        let _ = prepaint
            .line
            .paint(origin, line_height, TextAlign::Left, None, window, cx);

        if let Some(cursor) = prepaint.cursor_quad.take() {
            window.paint_quad(cursor);
        }

        self.input.update(cx, |state, _cx| {
            state.last_layout = Some(prepaint.line.clone());
            state.last_bounds = Some(bounds);
            state.scroll_x = prepaint.scroll_x;
        });
    }
}

fn sanitize_single_line(text: &str) -> String {
    text.replace("\r\n", " ").replace(['\r', '\n'], " ")
}

fn offset_from_utf16_in(text: &str, offset: usize) -> usize {
    let mut utf8 = 0;
    let mut utf16 = 0;
    for ch in text.chars() {
        if utf16 >= offset {
            break;
        }
        utf16 += ch.len_utf16();
        utf8 += ch.len_utf8();
    }
    utf8
}

fn range_from_utf16_in(text: &str, range: &Range<usize>) -> Range<usize> {
    let start = offset_from_utf16_in(text, range.start);
    let end = offset_from_utf16_in(text, range.end);
    start.min(end)..start.max(end)
}

fn clamp_boundary(text: &str, offset: usize) -> usize {
    let mut idx = offset.min(text.len());
    while idx > 0 && !text.is_char_boundary(idx) {
        idx -= 1;
    }
    idx
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CharClass {
    Whitespace,
    Word,
    Punct,
}

fn char_class(ch: char) -> CharClass {
    if ch.is_whitespace() {
        CharClass::Whitespace
    } else if is_word_char(ch) {
        CharClass::Word
    } else {
        CharClass::Punct
    }
}

#[cfg(test)]
mod tests {
    use gpui::Keystroke;

    use super::{offset_from_utf16_in, range_from_utf16_in};

    #[test]
    fn utf16_ranges_handle_multibyte_and_reversed_bounds() {
        let text = "a🎵漢b";
        assert_eq!(offset_from_utf16_in(text, 0), 0);
        assert_eq!(offset_from_utf16_in(text, 1), 1);
        // '🎵' is 2 UTF-16 code units and 4 UTF-8 bytes.
        assert_eq!(offset_from_utf16_in(text, 3), 5);
        // '漢' is 1 UTF-16 code unit and 3 UTF-8 bytes.
        assert_eq!(offset_from_utf16_in(text, 4), 8);
        assert_eq!(
            range_from_utf16_in(text, &std::ops::Range { start: 4, end: 1 }),
            1..8
        );
        assert_eq!(
            range_from_utf16_in(text, &std::ops::Range { start: 99, end: 0 }),
            0..text.len()
        );
    }

    #[test]
    fn all_input_and_menu_keystrokes_parse() {
        for key in [
            "backspace",
            "shift-backspace",
            "delete",
            "left",
            "right",
            "shift-left",
            "shift-right",
            "home",
            "end",
            "shift-home",
            "shift-end",
            "enter",
            "cmd-a",
            "cmd-c",
            "cmd-x",
            "cmd-v",
            "cmd-enter",
            "alt-backspace",
            "alt-delete",
            "cmd-backspace",
            "ctrl-u",
            "ctrl-k",
            "ctrl-w",
            "alt-left",
            "alt-right",
            "alt-shift-left",
            "alt-shift-right",
            "cmd-left",
            "cmd-right",
            "ctrl-a",
            "ctrl-e",
            "cmd-shift-left",
            "cmd-shift-right",
            "ctrl-c",
            "ctrl-x",
            "ctrl-v",
            "ctrl-enter",
            "ctrl-backspace",
            "ctrl-delete",
            "ctrl-left",
            "ctrl-right",
            "ctrl-shift-left",
            "ctrl-shift-right",
            "up",
            "down",
            "escape",
        ] {
            Keystroke::parse(key).unwrap_or_else(|err| panic!("invalid keystroke {key:?}: {err}"));
        }
    }
}
