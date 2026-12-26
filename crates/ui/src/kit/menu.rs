//! Native popup, context, and dropdown menus hosted in [`crate::kit::Root`].

use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::rc::Rc;

use gpui::{
    AnyElement, App, AppContext as _, Bounds, BoxShadow, ClickEvent, Context, DismissEvent,
    Entity, EventEmitter, FocusHandle, Focusable, Global, InteractiveElement, IntoElement,
    KeyBinding, MouseButton, MouseDownEvent, ParentElement, Pixels, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement, Styled, Subscription, WeakEntity, Window, WindowId,
    actions, canvas, div, hsla, point, prelude::FluentBuilder as _, px, svg,
};

use crate::theme::palette;

const MENU_CONTEXT: &str = "OverturePopupMenu";
const MENU_PADDING: f32 = 4.0;
const EDGE_MARGIN: f32 = 6.0;
const DEFAULT_MIN_WIDTH: f32 = 160.0;
const ITEM_HEIGHT: f32 = 30.0;
const ICON_SIZE: f32 = 15.0;

actions!(
    overture_menu,
    [
        MenuUp,
        MenuDown,
        MenuLeft,
        MenuRight,
        MenuConfirm,
        MenuCancel
    ]
);

/// Registers keyboard navigation bindings for popup menus.
pub(crate) fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("up", MenuUp, Some(MENU_CONTEXT)),
        KeyBinding::new("down", MenuDown, Some(MENU_CONTEXT)),
        KeyBinding::new("left", MenuLeft, Some(MENU_CONTEXT)),
        KeyBinding::new("right", MenuRight, Some(MENU_CONTEXT)),
        KeyBinding::new("enter", MenuConfirm, Some(MENU_CONTEXT)),
        KeyBinding::new("escape", MenuCancel, Some(MENU_CONTEXT)),
    ]);
}

type ClickHandler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;
type CustomRenderer = Rc<dyn Fn(&mut Window, &mut App) -> AnyElement>;
type MenuBuilder = Rc<dyn Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu>;

/// One clickable row in a [`PopupMenu`].
pub struct PopupMenuItem {
    label: Option<SharedString>,
    custom: Option<CustomRenderer>,
    icon: Option<SharedString>,
    checked: bool,
    disabled: bool,
    on_click: Option<ClickHandler>,
}

impl fmt::Debug for PopupMenuItem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PopupMenuItem")
            .field("label", &self.label)
            .field("checked", &self.checked)
            .field("disabled", &self.disabled)
            .finish_non_exhaustive()
    }
}

impl PopupMenuItem {
    /// Creates a standard text item.
    #[must_use]
    pub fn new(label: impl Into<SharedString>) -> Self {
        Self {
            label: Some(label.into()),
            custom: None,
            icon: None,
            checked: false,
            disabled: false,
            on_click: None,
        }
    }

    /// Creates an item rendered by a custom element builder.
    #[must_use]
    pub fn element<E: IntoElement>(
        render: impl Fn(&mut Window, &mut App) -> E + 'static,
    ) -> Self {
        Self {
            label: None,
            custom: Some(Rc::new(move |window, cx| {
                render(window, cx).into_any_element()
            })),
            icon: None,
            checked: false,
            disabled: false,
            on_click: None,
        }
    }

    /// Sets an SVG asset path drawn before the label.
    #[must_use]
    pub fn icon(mut self, path: impl Into<SharedString>) -> Self {
        self.icon = Some(path.into());
        self
    }

    /// Marks the item with a checkmark when `checked` is true.
    #[must_use]
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    /// Prevents the item from being clicked or selected.
    #[must_use]
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Sets the callback invoked when the item is activated.
    #[must_use]
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

enum MenuEntry {
    Item(PopupMenuItem),
    Label(SharedString),
    Separator,
    Submenu {
        icon: Option<SharedString>,
        label: SharedString,
        menu: Entity<PopupMenu>,
    },
}

impl MenuEntry {
    fn is_selectable(&self) -> bool {
        match self {
            Self::Item(item) => !item.disabled,
            Self::Submenu { .. } => true,
            Self::Label(_) | Self::Separator => false,
        }
    }
}

/// Interactive popup menu supporting items, section labels, separators, and submenus.
pub struct PopupMenu {
    focus_handle: FocusHandle,
    entries: Vec<MenuEntry>,
    min_w: Pixels,
    selected: Option<usize>,
    open_submenu: Option<usize>,
    row_bounds: Rc<std::cell::RefCell<HashMap<usize, Bounds<Pixels>>>>,
    scroll: ScrollHandle,
    is_submenu: bool,
    parent: Option<WeakEntity<Self>>,
    _subscriptions: Vec<Subscription>,
}

impl fmt::Debug for PopupMenu {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PopupMenu")
            .field("entries", &self.entries.len())
            .field("selected", &self.selected)
            .finish_non_exhaustive()
    }
}

impl EventEmitter<DismissEvent> for PopupMenu {}

impl Focusable for PopupMenu {
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl PopupMenu {
    fn build(
        window: &mut Window,
        cx: &mut App,
        is_submenu: bool,
        parent: Option<WeakEntity<Self>>,
        builder: impl FnOnce(Self, &mut Window, &mut Context<Self>) -> Self,
    ) -> Entity<Self> {
        cx.new(|cx| {
            let menu = Self {
                focus_handle: cx.focus_handle(),
                entries: Vec::new(),
                min_w: px(DEFAULT_MIN_WIDTH),
                selected: None,
                open_submenu: None,
                row_bounds: Rc::new(std::cell::RefCell::new(HashMap::new())),
                scroll: ScrollHandle::new(),
                is_submenu,
                parent,
                _subscriptions: Vec::new(),
            };
            builder(menu, window, cx)
        })
    }

    /// Sets the minimum width of the menu.
    #[must_use]
    pub fn min_w(mut self, width: Pixels) -> Self {
        self.min_w = width;
        self
    }

    /// Appends a non-interactive section heading.
    #[must_use]
    pub fn label(mut self, text: impl Into<SharedString>) -> Self {
        self.entries.push(MenuEntry::Label(text.into()));
        self
    }

    /// Appends a clickable item.
    #[must_use]
    pub fn item(mut self, item: PopupMenuItem) -> Self {
        self.entries.push(MenuEntry::Item(item));
        self
    }

    /// Appends a horizontal divider.
    #[must_use]
    pub fn separator(mut self) -> Self {
        self.entries.push(MenuEntry::Separator);
        self
    }

    /// Appends a submenu entry with an optional leading icon.
    #[must_use]
    pub fn submenu_with_icon(
        mut self,
        icon: Option<SharedString>,
        label: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
        builder: impl Fn(Self, &mut Window, &mut Context<Self>) -> Self + 'static,
    ) -> Self {
        let parent = cx.entity().downgrade();
        let sub = Self::build(window, cx, true, Some(parent), builder);
        let sub_sub = cx.subscribe(&sub, |_, _, _: &DismissEvent, cx| {
            cx.emit(DismissEvent);
        });
        self._subscriptions.push(sub_sub);
        self.entries.push(MenuEntry::Submenu {
            icon,
            label: label.into(),
            menu: sub,
        });
        self
    }

    fn has_leading_column(&self) -> bool {
        self.entries.iter().any(|entry| match entry {
            MenuEntry::Item(item) => item.icon.is_some() || item.checked,
            MenuEntry::Submenu { icon, .. } => icon.is_some(),
            MenuEntry::Label(_) | MenuEntry::Separator => false,
        })
    }

    fn move_selection(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let len = self.entries.len();
        if len == 0 {
            return;
        }
        let start = match self.selected {
            Some(ix) => ix as isize,
            None => {
                if delta > 0 {
                    -1
                } else {
                    len as isize
                }
            }
        };
        for step in 1..=len {
            let next = (start + delta * step as isize).rem_euclid(len as isize) as usize;
            if self.entries[next].is_selectable() {
                self.selected = Some(next);
                if self.open_submenu.take().is_some() {
                    window.refresh();
                }
                cx.notify();
                return;
            }
        }
    }

    fn on_up(&mut self, _: &MenuUp, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, window, cx);
    }

    fn on_down(&mut self, _: &MenuDown, window: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(1, window, cx);
    }

    fn on_right(&mut self, _: &MenuRight, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(ix) = self.selected
            && let Some(MenuEntry::Submenu { menu, .. }) = self.entries.get(ix)
        {
            self.open_submenu = Some(ix);
            let sub = menu.clone();
            sub.update(cx, |sub, cx| {
                sub.move_selection(1, window, cx);
                window.focus(&sub.focus_handle, cx);
            });
            window.refresh();
            cx.notify();
        }
    }

    fn on_left(&mut self, _: &MenuLeft, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_submenu {
            self.selected = None;
            self.open_submenu = None;
            if let Some(parent) = self.parent.as_ref().and_then(WeakEntity::upgrade) {
                parent.update(cx, |parent, cx| {
                    parent.open_submenu = None;
                    window.focus(&parent.focus_handle, cx);
                    cx.notify();
                });
            } else {
                window.blur(cx);
            }
            window.refresh();
            cx.notify();
        }
    }

    fn on_confirm(&mut self, _: &MenuConfirm, window: &mut Window, cx: &mut Context<Self>) {
        let Some(ix) = self.selected else {
            return;
        };
        match self.entries.get(ix) {
            Some(MenuEntry::Item(item)) if !item.disabled => {
                let handler = item.on_click.clone();
                close_active(window, cx);
                if let Some(handler) = handler {
                    handler(&ClickEvent::default(), window, cx);
                }
            }
            Some(MenuEntry::Submenu { menu, .. }) => {
                self.open_submenu = Some(ix);
                let sub = menu.clone();
                sub.update(cx, |sub, cx| {
                    sub.move_selection(1, window, cx);
                    window.focus(&sub.focus_handle, cx);
                });
                window.refresh();
                cx.notify();
            }
            _ => {}
        }
    }

    fn on_cancel(&mut self, _: &MenuCancel, window: &mut Window, cx: &mut Context<Self>) {
        close_active(window, cx);
    }

    fn active_submenu_info(&self) -> Option<(usize, Entity<Self>, Bounds<Pixels>)> {
        let ix = self.open_submenu?;
        let MenuEntry::Submenu { menu, .. } = self.entries.get(ix)? else {
            return None;
        };
        let bounds = self.row_bounds.borrow().get(&ix).copied()?;
        Some((ix, menu.clone(), bounds))
    }

    fn has_focus(&self, window: &Window, cx: &App) -> bool {
        if self.focus_handle.is_focused(window) {
            return true;
        }
        self.entries.iter().any(|entry| match entry {
            MenuEntry::Submenu { menu, .. } => menu.read(cx).has_focus(window, cx),
            _ => false,
        })
    }
}

impl Render for PopupMenu {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let has_leading = self.has_leading_column();
        let viewport_h = f32::from(visible_bounds(window).size.height);
        let max_h = (viewport_h - 2.0 * EDGE_MARGIN - 16.0).max(120.0);

        let rows: Vec<AnyElement> = self
            .entries
            .iter()
            .enumerate()
            .map(|(ix, entry)| match entry {
                MenuEntry::Separator => div()
                    .my(px(4.0))
                    .mx(px(8.0))
                    .h(px(1.0))
                    .bg(palette.line)
                    .into_any_element(),
                MenuEntry::Label(text) => div()
                    .px(px(10.0))
                    .pt(px(6.0))
                    .pb(px(4.0))
                    .text_size(px(11.0))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .text_color(palette.fg3)
                    .child(text.clone())
                    .into_any_element(),
                MenuEntry::Item(item) => {
                    let selected = self.selected == Some(ix);
                    let disabled = item.disabled;
                    let handler = item.on_click.clone();
                    let label = item.label.clone();
                    let custom = item.custom.as_ref().map(|f| f(window, cx));
                    let icon = item.icon.clone();
                    let checked = item.checked;

                    let leading = has_leading.then(|| {
                        let glyph = if checked {
                            Some(
                                svg()
                                    .path("icons/check.svg")
                                    .size(px(14.0))
                                    .flex_none()
                                    .text_color(palette.accent),
                            )
                        } else {
                            icon.map(|path| {
                                svg()
                                    .path(path)
                                    .size(px(ICON_SIZE))
                                    .flex_none()
                                    .text_color(if disabled { palette.fg3 } else { palette.fg2 })
                            })
                        };
                        div()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .children(glyph)
                    });

                    div()
                        .id(("menu-item", ix))
                        .h(px(ITEM_HEIGHT))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(13.0))
                        .text_color(if disabled { palette.fg3 } else { palette.fg })
                        .when(!disabled, |d| {
                            d.cursor_pointer()
                                .when(selected, |d| d.bg(palette.bg4))
                                .hover(move |s| s.bg(palette.bg4))
                                .on_mouse_move(cx.listener(move |this, _, window, cx| {
                                    let closed_sub = this.open_submenu.take().is_some();
                                    if this.selected != Some(ix) || closed_sub {
                                        this.selected = Some(ix);
                                        if closed_sub {
                                            window.refresh();
                                        }
                                        cx.notify();
                                    }
                                }))
                                .on_click(move |event, window, cx| {
                                    cx.stop_propagation();
                                    close_active(window, cx);
                                    if let Some(handler) = &handler {
                                        handler(event, window, cx);
                                    }
                                })
                        })
                        .children(leading)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .when_some(label, |d, text| d.child(text))
                                .when_some(custom, |d, el| d.child(el)),
                        )
                        .into_any_element()
                }
                MenuEntry::Submenu { icon, label, .. } => {
                    let selected = self.selected == Some(ix) || self.open_submenu == Some(ix);
                    let row_bounds = Rc::clone(&self.row_bounds);

                    let leading = has_leading.then(|| {
                        div()
                            .w(px(18.0))
                            .h(px(18.0))
                            .flex_none()
                            .flex()
                            .items_center()
                            .justify_center()
                            .when_some(icon.clone(), |d, path| {
                                d.child(
                                    svg()
                                        .path(path)
                                        .size(px(ICON_SIZE))
                                        .flex_none()
                                        .text_color(palette.fg2),
                                )
                            })
                    });

                    div()
                        .id(("menu-sub", ix))
                        .relative()
                        .h(px(ITEM_HEIGHT))
                        .px(px(10.0))
                        .rounded(px(6.0))
                        .flex()
                        .items_center()
                        .gap(px(8.0))
                        .text_size(px(13.0))
                        .text_color(palette.fg)
                        .cursor_pointer()
                        .when(selected, |d| d.bg(palette.bg4))
                        .hover(move |s| s.bg(palette.bg4))
                        .on_mouse_move(cx.listener(move |this, _, window, cx| {
                            let sub_changed = this.open_submenu != Some(ix);
                            if this.selected != Some(ix) || sub_changed {
                                this.selected = Some(ix);
                                this.open_submenu = Some(ix);
                                if sub_changed {
                                    window.refresh();
                                }
                                cx.notify();
                            }
                        }))
                        .on_mouse_down(MouseButton::Left, |_, window, cx| {
                            cx.stop_propagation();
                            window.prevent_default();
                        })
                        .children(leading)
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .child(
                            svg()
                                .path("icons/chevron-right.svg")
                                .size(px(14.0))
                                .flex_none()
                                .text_color(palette.fg2),
                        )
                        .child(
                            canvas(
                                move |bounds, _, _| {
                                    row_bounds.borrow_mut().insert(ix, bounds);
                                },
                                |_, _, _, _| {},
                            )
                            .absolute()
                            .inset_0(),
                        )
                        .into_any_element()
                }
            })
            .collect();

        div()
            .id(if self.is_submenu {
                "popup-submenu"
            } else {
                "popup-menu"
            })
            .occlude()
            .key_context(MENU_CONTEXT)
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(Self::on_up))
            .on_action(cx.listener(Self::on_down))
            .on_action(cx.listener(Self::on_left))
            .on_action(cx.listener(Self::on_right))
            .on_action(cx.listener(Self::on_confirm))
            .on_action(cx.listener(Self::on_cancel))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .min_w(self.min_w)
            .max_h(px(max_h))
            .p(px(MENU_PADDING))
            .rounded(px(10.0))
            .bg(palette.bg3)
            .border_1()
            .border_color(palette.line)
            .shadow(vec![BoxShadow {
                color: hsla(0.0, 0.0, 0.0, 0.36),
                offset: point(px(0.0), px(8.0)),
                blur_radius: px(24.0),
                spread_radius: px(0.0),
                inset: false,
            }])
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .children(rows)
    }
}

/// How an active top-level popup menu is anchored inside the window.
#[derive(Clone, Copy)]
enum Anchor {
    /// Context menu at a pointer location.
    Point(Point<Pixels>),
    /// Dropdown menu attached to a trigger element's bounds.
    Trigger(Bounds<Pixels>),
}

type MeasuredSize = Rc<Cell<Option<gpui::Size<Pixels>>>>;
type SubMeasuredSize = Rc<Cell<Option<(usize, gpui::Size<Pixels>)>>>;

struct ActiveMenu {
    menu: Entity<PopupMenu>,
    anchor: Anchor,
    previous_focus: Option<FocusHandle>,
    measured_size: MeasuredSize,
    sub_measured: SubMeasuredSize,
    _dismiss: Subscription,
}

#[derive(Default)]
struct MenuRegistry {
    by_window: HashMap<WindowId, ActiveMenu>,
}

impl Global for MenuRegistry {}

/// Removes any active menu entry for a window that is being closed/released.
pub(crate) fn clear_window(id: WindowId, cx: &mut App) {
    if cx.has_global::<MenuRegistry>() {
        cx.global_mut::<MenuRegistry>().by_window.remove(&id);
    }
}

fn close_active(window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let removed = cx
        .has_global::<MenuRegistry>()
        .then(|| cx.global_mut::<MenuRegistry>().by_window.remove(&id))
        .flatten();
    if let Some(active) = removed {
        if let Some(prev) = active.previous_focus
            && (window.focused(cx).is_none() || active.menu.read(cx).has_focus(window, cx))
        {
            window.focus(&prev, cx);
        }
        window.refresh();
    }
}

fn open_menu(anchor: Anchor, builder: MenuBuilder, window: &mut Window, cx: &mut App) {
    let id = window.window_handle().window_id();
    let previous_focus = cx
        .try_global::<MenuRegistry>()
        .and_then(|reg| reg.by_window.get(&id))
        .and_then(|existing| existing.previous_focus.clone())
        .or_else(|| window.focused(cx));

    let menu = PopupMenu::build(window, cx, false, None, move |menu, window, cx| {
        builder(menu, window, cx)
    });
    let focus = menu.read(cx).focus_handle.clone();
    window.focus(&focus, cx);

    let dismiss = window.subscribe(&menu, cx, |_, _: &DismissEvent, window, cx| {
        close_active(window, cx);
    });

    if !cx.has_global::<MenuRegistry>() {
        cx.set_global(MenuRegistry::default());
    }
    cx.global_mut::<MenuRegistry>().by_window.insert(
        id,
        ActiveMenu {
            menu,
            anchor,
            previous_focus,
            measured_size: Rc::new(Cell::new(None)),
            sub_measured: Rc::new(Cell::new(None)),
            _dismiss: dismiss,
        },
    );
    window.refresh();
}

/// Returns the visible inner window bounds in window coordinates (excluding Linux CSD shadow/border).
fn visible_bounds(window: &Window) -> Bounds<Pixels> {
    let viewport = window.viewport_size();
    #[cfg(target_os = "linux")]
    if let gpui::Decorations::Client { tiling } = window.window_decorations() {
        let pad = crate::kit::window_paddings(window);
        let left = pad.left + px(f32::from(!tiling.left));
        let top = pad.top + px(f32::from(!tiling.top));
        let right = pad.right + px(f32::from(!tiling.right));
        let bottom = pad.bottom + px(f32::from(!tiling.bottom));
        return Bounds::new(
            point(left, top),
            gpui::size(
                (viewport.width - left - right).max(px(0.0)),
                (viewport.height - top - bottom).max(px(0.0)),
            ),
        );
    }
    Bounds::new(Point::default(), viewport)
}

fn size_changed(prev: Option<gpui::Size<Pixels>>, next: gpui::Size<Pixels>) -> bool {
    match prev {
        None => true,
        Some(prev) => {
            (f32::from(prev.width) - f32::from(next.width)).abs() > 0.5
                || (f32::from(prev.height) - f32::from(next.height)).abs() > 0.5
        }
    }
}

/// Computes a clamped top-left position inside `bounds` for a menu of size `menu_size`.
fn place_menu(
    anchor: Anchor,
    menu_size: gpui::Size<Pixels>,
    bounds: Bounds<Pixels>,
) -> Point<Pixels> {
    let min_x = f32::from(bounds.left()) + EDGE_MARGIN;
    let min_y = f32::from(bounds.top()) + EDGE_MARGIN;
    let max_x = f32::from(bounds.right()) - EDGE_MARGIN;
    let max_y = f32::from(bounds.bottom()) - EDGE_MARGIN;
    let mw = f32::from(menu_size.width);
    let mh = f32::from(menu_size.height);

    let (raw_x, raw_y) = match anchor {
        Anchor::Point(pos) => {
            let x = f32::from(pos.x);
            let y = f32::from(pos.y);
            let x = if x + mw > max_x {
                (x - mw).max(min_x)
            } else {
                x
            };
            let y = if y + mh > max_y {
                (y - mh).max(min_y)
            } else {
                y
            };
            (x, y)
        }
        Anchor::Trigger(trigger) => {
            let gap = 4.0;
            let x = f32::from(trigger.origin.x);
            let below = f32::from(trigger.bottom()) + gap;
            let above = f32::from(trigger.origin.y) - gap - mh;
            let y = if below + mh <= max_y || above < min_y {
                below
            } else {
                above
            };
            (x, y)
        }
    };

    let x = raw_x.clamp(min_x, (max_x - mw).max(min_x));
    let y = raw_y.clamp(min_y, (max_y - mh).max(min_y));
    point(px(x), px(y))
}

/// Computes a clamped top-left position for a submenu opened from `row_bounds`.
fn place_submenu(
    row_bounds: Bounds<Pixels>,
    sub_size: gpui::Size<Pixels>,
    bounds: Bounds<Pixels>,
) -> Point<Pixels> {
    let min_x = f32::from(bounds.left()) + EDGE_MARGIN;
    let min_y = f32::from(bounds.top()) + EDGE_MARGIN;
    let max_x = f32::from(bounds.right()) - EDGE_MARGIN;
    let max_y = f32::from(bounds.bottom()) - EDGE_MARGIN;
    let sw = f32::from(sub_size.width);
    let sh = f32::from(sub_size.height);

    let right_x = f32::from(row_bounds.right()) + 2.0;
    let left_x = f32::from(row_bounds.left()) - 2.0 - sw;
    let x = if right_x + sw <= max_x || left_x < min_x {
        right_x
    } else {
        left_x
    }
    .clamp(min_x, (max_x - sw).max(min_x));

    let y = (f32::from(row_bounds.top()) - MENU_PADDING).clamp(min_y, (max_y - sh).max(min_y));
    point(px(x), px(y))
}

/// Renders the currently active popup menu (and its open submenu) for `window`, if any.
pub(crate) fn render_active(window: &mut Window, cx: &mut App) -> Option<AnyElement> {
    let id = window.window_handle().window_id();
    let (menu, anchor, measured, sub_measured) = {
        let reg = cx.try_global::<MenuRegistry>()?;
        let active = reg.by_window.get(&id)?;
        (
            active.menu.clone(),
            active.anchor,
            Rc::clone(&active.measured_size),
            Rc::clone(&active.sub_measured),
        )
    };

    let bounds = visible_bounds(window);
    let known_size = measured
        .get()
        .unwrap_or_else(|| gpui::size(menu.read(cx).min_w, px(220.0)));
    let pos = place_menu(anchor, known_size, bounds);

    let submenu_el = menu
        .read(cx)
        .active_submenu_info()
        .map(|(sub_ix, sub, row_bounds)| {
            let cached = sub_measured
                .get()
                .filter(|(ix, _)| *ix == sub_ix)
                .map(|(_, size)| size);
            let sub_known = cached.unwrap_or_else(|| gpui::size(sub.read(cx).min_w, px(180.0)));
            let sub_pos = place_submenu(row_bounds, sub_known, bounds);
            let sub_measured_capture = Rc::clone(&sub_measured);
            div()
                .absolute()
                .left(sub_pos.x)
                .top(sub_pos.y)
                .child(sub)
                .child(
                    canvas(
                        move |measured_bounds, window, _| {
                            let prev = sub_measured_capture
                                .get()
                                .filter(|(ix, _)| *ix == sub_ix)
                                .map(|(_, size)| size);
                            if size_changed(prev, measured_bounds.size) {
                                sub_measured_capture.set(Some((sub_ix, measured_bounds.size)));
                                window.refresh();
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .inset_0(),
                )
        });

    let measured_capture = Rc::clone(&measured);
    Some(
        div()
            .id("popup-menu-backdrop")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(MouseButton::Left, |_, window, cx| {
                cx.stop_propagation();
                close_active(window, cx);
            })
            .on_mouse_down(MouseButton::Right, |_, window, cx| {
                cx.stop_propagation();
                close_active(window, cx);
            })
            .on_mouse_down(MouseButton::Middle, |_, window, cx| {
                cx.stop_propagation();
                close_active(window, cx);
            })
            .child(
                div()
                    .absolute()
                    .left(pos.x)
                    .top(pos.y)
                    .child(menu)
                    .child(
                        canvas(
                            move |measured_bounds, window, _| {
                                if size_changed(measured_capture.get(), measured_bounds.size) {
                                    measured_capture.set(Some(measured_bounds.size));
                                    window.refresh();
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .inset_0(),
                    ),
            )
            .children(submenu_el)
            .into_any_element(),
    )
}

/// Adds right-click context menus to any interactive element.
pub trait ContextMenuExt: InteractiveElement + Sized {
    /// Opens a [`PopupMenu`] at the cursor on right-click.
    fn context_menu(
        self,
        builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        let builder: MenuBuilder = Rc::new(builder);
        self.on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, window, cx| {
            cx.stop_propagation();
            window.prevent_default();
            open_menu(Anchor::Point(event.position), Rc::clone(&builder), window, cx);
        })
    }
}

impl<E: InteractiveElement> ContextMenuExt for E {}

/// Adds left-click dropdown menus anchored to the trigger element.
pub trait DropdownMenu: InteractiveElement + ParentElement + Styled + Sized {
    /// Opens a [`PopupMenu`] below (or above) this element on left-click.
    fn dropdown_menu(
        self,
        builder: impl Fn(PopupMenu, &mut Window, &mut Context<PopupMenu>) -> PopupMenu + 'static,
    ) -> Self {
        let builder: MenuBuilder = Rc::new(builder);
        let bounds_cell: Rc<Cell<Bounds<Pixels>>> = Rc::new(Cell::new(Bounds::default()));
        let bounds_for_paint = Rc::clone(&bounds_cell);

        self.relative()
            .child(
                canvas(
                    move |bounds, _, _| {
                        bounds_for_paint.set(bounds);
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .inset_0(),
            )
            .on_mouse_down(MouseButton::Left, move |event: &MouseDownEvent, window, cx| {
                cx.stop_propagation();
                window.prevent_default();
                let bounds = bounds_cell.get();
                let anchor = if bounds.size.width > px(0.0) && bounds.size.height > px(0.0) {
                    Anchor::Trigger(bounds)
                } else {
                    Anchor::Point(event.position)
                };
                open_menu(anchor, Rc::clone(&builder), window, cx);
            })
    }
}

impl<E: InteractiveElement + ParentElement + Styled> DropdownMenu for E {}
