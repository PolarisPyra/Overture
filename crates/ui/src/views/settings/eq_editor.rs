//! The band editor of the Equalizer pane: draggable sliders, the values of the
//! selected band and the tools that reshape the whole curve.

// Rust guideline compliant 2026-10-09

use gpui::{
    AnyElement, App, AppContext as _, Context, ElementId, Entity, InteractiveElement as _,
    IntoElement, MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    component::input::{InputEvent, InputState},
    div,
    prelude::FluentBuilder as _,
    px,
};
use overture_system::{
    Config,
    settings::{BAND_LIMIT_DB, EqProfile, FilterKind, MAX_BANDS, ParametricBand, Speaker},
};

use super::{Kit, signed};
use crate::{
    assets::{Icon, icon},
    components::{
        controls::switch,
        dialog::field,
        pointer::{Measured, capture, fraction, measure},
        toast,
    },
    store::Store,
    theme::{Palette, palette},
};

/// Name of the profile that edits to a preset are kept in.
const CUSTOM_PROFILE: &str = "Custom";
/// Height of the bar showing one band's gain.
const BAND_BAR_HEIGHT: f32 = 160.0;
/// Width of the bar showing one band's gain, and height of the preamp's.
const BAND_BAR_WIDTH: f32 = 6.0;
/// Size of the buttons above and below a band's bar, and the least width of a band.
const BAND_BUTTON: f32 = 34.0;
/// Diameter of the knob on a bar.
const KNOB: f32 = 14.0;
/// Length of the preamp's bar.
const PREAMP_WIDTH: f32 = 240.0;
/// Width of one value field of the selected band.
const FIELD_WIDTH: f32 = 112.0;
/// How far a button moves a gain, in dB.
const GAIN_STEP_DB: f32 = 0.5;
/// Factor Expand multiplies every gain by.
const EXPAND_RATIO: f32 = 1.25;
/// Factor Compress multiplies every gain by; it undoes Expand.
const COMPRESS_RATIO: f32 = 0.8;

/// Filter types in menu order.
const KINDS: [(FilterKind, &str); 7] = [
    (FilterKind::Peak, "Peak"),
    (FilterKind::LowShelf, "Low shelf"),
    (FilterKind::HighShelf, "High shelf"),
    (FilterKind::LowPass, "Low pass"),
    (FilterKind::HighPass, "High pass"),
    (FilterKind::Notch, "Notch"),
    (FilterKind::BandPass, "Band pass"),
];

/// Changes the active equalizer profile, moving edits of a preset into [`CUSTOM_PROFILE`].
///
/// The user's own profiles are changed in place.
pub(super) fn edit_profile(config: &mut Config, edit: impl FnOnce(&mut EqProfile)) {
    let mut profile = config
        .dsp
        .profile(&config.dsp.active_profile)
        .cloned()
        .unwrap_or_default();
    if EqProfile::is_preset_name(&profile.name) {
        CUSTOM_PROFILE.clone_into(&mut profile.name);
    }
    edit(&mut profile);
    config.dsp.active_profile.clone_from(&profile.name);
    config.dsp.upsert_profile(profile);
}

/// Applies `change` to the settings and offers to undo what it did to the profiles.
pub(super) fn change_with_undo(
    store: &Entity<Store>,
    message: impl Into<SharedString>,
    change: impl FnOnce(&mut Config),
    cx: &mut App,
) {
    let before = store.read(cx).config.dsp.clone();
    store.update(cx, |store, cx| store.change_settings(change, cx));
    let store = store.clone();
    toast::show(
        message,
        Some(std::rc::Rc::new(move |cx: &mut App| {
            let (profiles, active) = (before.profiles.clone(), before.active_profile.clone());
            store.update(cx, |store, cx| {
                store.change_settings(
                    |config| {
                        config.dsp.profiles = profiles;
                        config.dsp.active_profile = active;
                    },
                    cx,
                );
            });
        })),
        cx,
    );
}

/// A frequency as "31", "1k" or "2.5k".
fn band_label(hz: f32) -> String {
    if hz >= 1_000.0 {
        format!("{}k", trimmed(hz / 1_000.0, 1))
    } else {
        format!("{hz:.0}")
    }
}

/// `value` with at most `decimals` decimals and no trailing zeros.
fn trimmed(value: f32, decimals: usize) -> String {
    let text = format!("{value:.decimals$}");
    let text = if text.contains('.') {
        text.trim_end_matches('0').trim_end_matches('.')
    } else {
        &text
    };
    if text == "-0" { "0" } else { text }.to_owned()
}

/// Reads a typed value such as "1000", "1.5k", "80 Hz" or "-3,5 dB".
fn typed(text: &str) -> Option<f32> {
    let text = text.trim().to_lowercase().replace(',', ".");
    let text = text.trim_end_matches("hz").trim_end_matches("db").trim();
    let (number, factor) = match text.strip_suffix('k') {
        Some(number) => (number.trim(), 1_000.0),
        None => (text, 1.0),
    };
    let value = number.parse::<f32>().ok()? * factor;
    value.is_finite().then_some(value)
}

/// The gain at `fraction` of a bar, to a tenth of a dB.
fn gain_at(fraction: f32) -> f32 {
    ((fraction * 2.0 - 1.0) * BAND_LIMIT_DB * 10.0).round() / 10.0
}

/// Where `gain` sits on a bar, from 0 to 1.
fn fraction_of(gain: f32) -> f32 {
    ((gain / BAND_LIMIT_DB + 1.0) / 2.0).clamp(0.0, 1.0)
}

/// The slider being dragged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Drag {
    /// The gain of the selected band.
    Band,
    /// The preamp.
    Preamp,
}

/// The band the value fields show, so typed values never land on another one.
#[derive(Debug, Clone, PartialEq)]
struct Target {
    profile: String,
    speaker: Speaker,
    position: usize,
}

/// A value field and the text the editor last put in it.
struct ValueField {
    input: Entity<InputState>,
    shown: String,
}

/// Fields for the frequency, gain and quality of the selected band.
struct Fields {
    values: [ValueField; 3],
    target: Option<Target>,
    /// Whether the texts must be written again even where the user typed.
    stale: bool,
}

/// The sliders and values of the active equalizer profile.
pub(crate) struct EqEditor {
    store: Entity<Store>,
    speaker: Speaker,
    /// Position of the selected band among those of [`Self::speaker`].
    selected: usize,
    drag: Option<Drag>,
    /// Bounds of the first band's bar; all bars share its height.
    band_rail: Measured,
    preamp_rail: Measured,
    /// Scrolls the bands sideways when they do not all fit.
    bands_scroll: gpui::ScrollHandle,
    fields: Option<Fields>,
}

impl std::fmt::Debug for EqEditor {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EqEditor")
            .field("speaker", &self.speaker)
            .field("selected", &self.selected)
            .field("drag", &self.drag)
            .finish_non_exhaustive()
    }
}

impl EqEditor {
    /// An editor for the store's active equalizer profile.
    pub(crate) fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        cx.observe(&store, |_, _, cx| cx.notify()).detach();
        Self {
            store,
            speaker: Speaker::Both,
            selected: 0,
            drag: None,
            band_rail: Measured::default(),
            preamp_rail: Measured::default(),
            bands_scroll: gpui::ScrollHandle::new(),
            fields: None,
        }
    }

    fn profile(&self, cx: &App) -> EqProfile {
        let dsp = &self.store.read(cx).config.dsp;
        dsp.profile(&dsp.active_profile)
            .cloned()
            .unwrap_or_default()
    }

    /// The bands of `profile` for the chosen speaker.
    fn shown_bands(&self, profile: &EqProfile) -> Vec<ParametricBand> {
        let mut bands = profile.bands();
        bands.retain(|band| band.speaker == self.speaker);
        bands
    }

    fn edit(&self, change: impl FnOnce(&mut EqProfile), cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.change_settings(|config| edit_profile(config, change), cx);
        });
    }

    /// Changes the band of the chosen speaker at `position`.
    fn edit_band(
        &self,
        position: usize,
        change: impl FnOnce(&mut ParametricBand),
        cx: &mut Context<Self>,
    ) {
        let speaker = self.speaker;
        self.edit(
            |profile| {
                if let Some(band) = profile.bands_mut(speaker).nth(position) {
                    change(band);
                }
            },
            cx,
        );
    }

    /// Selects a band after storing what was typed for the previous one.
    fn select(&mut self, position: usize, cx: &mut Context<Self>) {
        self.commit(cx);
        self.selected = position;
        cx.notify();
    }

    fn choose_speaker(&mut self, speaker: Speaker, cx: &mut Context<Self>) {
        self.commit(cx);
        self.speaker = speaker;
        self.selected = 0;
        cx.notify();
    }

    /// Stores the values typed into the fields; text that is no number is dropped.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let Some(fields) = &mut self.fields else {
            return;
        };
        let mut values = [None; 3];
        for (value, field) in values.iter_mut().zip(&mut fields.values) {
            let text = field.input.read(cx).value().to_string();
            if text != field.shown {
                *value = typed(&text);
                field.shown = text;
                fields.stale = true;
            }
        }
        let Some(target) = fields.target.clone() else {
            return;
        };
        if fields.stale {
            cx.notify();
        }
        let current = self.store.read(cx).config.dsp.active_profile == target.profile
            && target.speaker == self.speaker;
        let [frequency, gain, q] = values;
        if !current || values == [None; 3] {
            return;
        }
        self.edit_band(
            target.position,
            |band| {
                band.frequency_hz = frequency.unwrap_or(band.frequency_hz);
                band.gain_db = gain.unwrap_or(band.gain_db);
                band.q = q.unwrap_or(band.q);
            },
            cx,
        );
    }

    /// Brings the value fields up to date with `band`, sparing text being typed.
    fn sync_fields(
        &mut self,
        profile: &str,
        band: Option<&ParametricBand>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let fields = self.fields.get_or_insert_with(|| {
            let mut value_field = || {
                let input = cx.new(|cx| InputState::new(window, cx));
                cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
                    if matches!(event, InputEvent::PressEnter { .. } | InputEvent::Blur) {
                        this.commit(cx);
                    }
                })
                .detach();
                ValueField {
                    input,
                    shown: String::new(),
                }
            };
            Fields {
                values: [value_field(), value_field(), value_field()],
                target: None,
                stale: true,
            }
        });
        let Some(band) = band else {
            fields.target = None;
            return;
        };
        let target = Target {
            profile: profile.to_owned(),
            speaker: self.speaker,
            position: self.selected,
        };
        let rewrite = fields.stale || fields.target.as_ref() != Some(&target);
        fields.target = Some(target);
        fields.stale = false;
        let texts = [
            trimmed(band.frequency_hz, 1),
            trimmed(band.gain_db, 2),
            trimmed(band.q, 3),
        ];
        for (field, text) in fields.values.iter_mut().zip(texts) {
            let current = field.input.read(cx).value().to_string();
            if current != text && (rewrite || current == field.shown) {
                field.input.update(cx, |input, cx| {
                    input.set_value(text.clone(), window, cx);
                });
                field.shown = text;
            } else if current == text {
                field.shown = text;
            }
        }
    }

    fn start_band_drag(
        &mut self,
        position: usize,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.select(position, cx);
        if event.click_count > 1 {
            // A double click puts the band back to flat.
            self.drag = None;
            self.edit_band(position, |band| band.gain_db = 0.0, cx);
            return;
        }
        self.drag = Some(Drag::Band);
        self.dragged(event.position, window, cx);
    }

    fn start_preamp_drag(
        &mut self,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.click_count > 1 {
            self.drag = None;
            self.edit(|profile| profile.preamp_db = 0.0, cx);
            return;
        }
        self.drag = Some(Drag::Preamp);
        self.dragged(event.position, window, cx);
    }

    fn dragged(&mut self, position: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        let profile = self.profile(cx);
        match self.drag {
            Some(Drag::Band) => {
                let gain = gain_at(fraction(self.band_rail.get(), position, true));
                let moved = self
                    .shown_bands(&profile)
                    .get(self.selected)
                    .is_some_and(|band| (band.gain_db - gain).abs() > f32::EPSILON);
                if moved {
                    self.edit_band(self.selected, |band| band.gain_db = gain, cx);
                }
            }
            Some(Drag::Preamp) => {
                let gain = gain_at(fraction(self.preamp_rail.get(), position, false));
                if (profile.preamp_db - gain).abs() > f32::EPSILON {
                    self.edit(|profile| profile.preamp_db = gain, cx);
                }
            }
            None => {}
        }
    }

    fn released(&mut self, _: Point<Pixels>, _: &mut Window, cx: &mut Context<Self>) {
        self.drag = None;
        cx.notify();
    }

    fn add_band(&mut self, cx: &mut Context<Self>) {
        self.commit(cx);
        let (speaker, after) = (self.speaker, self.selected);
        let mut added = None;
        self.edit(|profile| added = profile.add_band(speaker, after), cx);
        if let Some(position) = added {
            self.selected = position;
            self.bands_scroll.scroll_to_item(position);
        }
        cx.notify();
    }

    fn remove_band(&mut self, cx: &mut Context<Self>) {
        let (speaker, position) = (self.speaker, self.selected);
        if let Some(fields) = &mut self.fields {
            // Whatever was typed belonged to the band that goes away.
            fields.target = None;
            fields.stale = true;
        }
        self.edit(|profile| profile.remove_band(speaker, position), cx);
        cx.notify();
    }

    fn flatten(&mut self, cx: &mut Context<Self>) {
        self.commit(cx);
        let speaker = self.speaker;
        change_with_undo(
            &self.store,
            "Flattened the equalizer",
            |config| edit_profile(config, |profile| profile.scale_gains(speaker, 0.0)),
            cx,
        );
    }

    /// Runs one of the tools that change every gain of the chosen speaker.
    fn reshape(&mut self, tool: fn(&mut EqProfile, Speaker), cx: &mut Context<Self>) {
        self.commit(cx);
        let speaker = self.speaker;
        self.edit(|profile| tool(profile, speaker), cx);
    }

    /// One band: its gain, a raise button, the slider, a lower button and the frequency.
    fn band_column(
        &self,
        position: usize,
        band: &ParametricBand,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let selected = position == self.selected;
        let has_gain = band.kind.has_gain();
        let live = band.enabled && has_gain;
        let button = |name: &'static str, glyph: Icon, direction: f32, cx: &mut Context<Self>| {
            div()
                .id(name)
                .size(px(BAND_BUTTON))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.0))
                .bg(palette.bg3)
                .when(has_gain, |button| {
                    button.cursor_pointer().hover(|style| style.bg(palette.bg4))
                })
                .child(icon(
                    glyph,
                    12.0,
                    if has_gain { palette.fg } else { palette.fg3 },
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.select(position, cx);
                    if has_gain {
                        this.edit_band(
                            position,
                            |band| band.gain_db += direction * GAIN_STEP_DB,
                            cx,
                        );
                    }
                }))
        };
        let raise = button("raise", Icon::CaretUp, 1.0, cx);
        let lower = button("lower", Icon::CaretDown, -1.0, cx);
        let color = if live { palette.accent } else { palette.fg3 };
        let half = BAND_BAR_HEIGHT / 2.0;
        let level = (1.0 - fraction_of(band.gain_db)) * BAND_BAR_HEIGHT;
        let left = (BAND_BUTTON - BAND_BAR_WIDTH) / 2.0;
        // Boosts grow up from the middle of the bar, cuts grow down.
        let fill = div()
            .absolute()
            .left(px(0.0))
            .top(px(level.min(half)))
            .w(px(BAND_BAR_WIDTH))
            .h(px((level - half).abs().max(2.0)))
            .rounded(px(BAND_BAR_WIDTH / 2.0))
            .bg(color);
        let knob = div()
            .absolute()
            .left(px((BAND_BUTTON - KNOB) / 2.0))
            .top(px(level - KNOB / 2.0))
            .size(px(KNOB))
            .rounded_full()
            .bg(color);
        let slider = div()
            .relative()
            .w(px(BAND_BUTTON))
            .h(px(BAND_BAR_HEIGHT))
            .when(position == 0, |slider| {
                slider.child(measure(&self.band_rail))
            })
            .child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(0.0))
                    .w(px(BAND_BAR_WIDTH))
                    .h(px(BAND_BAR_HEIGHT))
                    .rounded(px(BAND_BAR_WIDTH / 2.0))
                    .bg(palette.bg4)
                    .when(has_gain, |bar| bar.child(fill)),
            )
            .when(has_gain, |slider| {
                slider.cursor_pointer().child(knob).on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.start_band_drag(position, event, window, cx);
                    }),
                )
            });
        let text = |text: String| {
            div()
                .text_size(crate::layout::font(12.0))
                .text_color(if selected { palette.fg } else { palette.fg2 })
                .child(text)
        };
        let value = if has_gain {
            format!("{:+.1}", band.gain_db)
        } else {
            // Pass and notch filters have no gain; their type says what they do.
            match band.kind {
                FilterKind::LowPass => "LP",
                FilterKind::HighPass => "HP",
                FilterKind::Notch => "NO",
                _ => "BP",
            }
            .to_owned()
        };
        div()
            .id(ElementId::NamedInteger("eq-band".into(), position as u64))
            .flex_1()
            .min_w(px(BAND_BUTTON))
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.0))
            .py(px(8.0))
            .rounded(px(8.0))
            .when(selected, |column| column.bg(palette.bg2))
            .when(!band.enabled, |column| column.opacity(0.5))
            .cursor_pointer()
            .on_click(cx.listener(move |this, _, _, cx| this.select(position, cx)))
            .child(text(value))
            .child(raise)
            .child(slider)
            .child(lower)
            .child(text(band_label(band.frequency_hz)))
            .into_any_element()
    }

    /// The values of the selected band, each of which can be typed or picked.
    fn band_values(
        &self,
        band: &ParametricBand,
        kit: &Kit<'_>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let palette = kit.palette;
        let position = self.selected;
        let labels = ["Frequency (Hz)", "Gain (dB)", "Quality (Q)"];
        let inputs = self
            .fields
            .iter()
            .flat_map(|fields| fields.values.iter().zip(labels))
            .filter(|(_, label)| band.kind.has_gain() || *label != labels[1])
            .map(|(value, label)| {
                div()
                    .w(px(FIELD_WIDTH))
                    .child(field(label, &value.input, palette))
            });
        let kinds = KINDS
            .iter()
            .map(|&(kind, name)| (kind, SharedString::from(name)))
            .collect();
        let editor = cx.entity();
        let kind = kit.pick(
            "eq-band-kind",
            kinds,
            Some(&band.kind),
            "Peak",
            move |kind, cx| {
                editor.update(cx, |this, cx| {
                    this.commit(cx);
                    this.edit_band(position, |band| band.kind = kind, cx);
                });
            },
            cx,
        );
        let editor = cx.entity();
        let enabled = switch("eq-band-enabled", band.enabled, palette, move |cx| {
            editor.update(cx, |this, cx| {
                this.commit(cx);
                this.edit_band(position, |band| band.enabled = !band.enabled, cx);
            });
        });
        let editor = cx.entity();
        let remove = kit.button(
            "eq-band-remove",
            "Remove",
            Some(Icon::Trash),
            true,
            move |_, cx| editor.update(cx, Self::remove_band),
        );
        div()
            .flex()
            .flex_wrap()
            .items_end()
            .gap(px(12.0))
            .py(px(12.0))
            .border_b_1()
            .border_color(palette.line)
            .children(inputs)
            .child(kind)
            .child(remove)
            .child(div().pb(px(9.0)).child(enabled))
            .into_any_element()
    }

    /// The buttons that add a band or reshape the whole curve.
    fn tools(&self, bands: usize, kit: &Kit<'_>, cx: &mut Context<Self>) -> AnyElement {
        let any = bands > 0;
        let tool = |id: &'static str,
                    label: &'static str,
                    change: fn(&mut EqProfile, Speaker),
                    cx: &mut Context<Self>| {
            let editor = cx.entity();
            kit.button(id, label, None, any, move |_, cx| {
                editor.update(cx, |this, cx| this.reshape(change, cx));
            })
        };
        let editor = cx.entity();
        let add = kit.button(
            "eq-band-add",
            if any { "Add band" } else { "Add bands" },
            Some(Icon::Plus),
            bands < MAX_BANDS,
            move |_, cx| editor.update(cx, Self::add_band),
        );
        let editor = cx.entity();
        let flatten = kit.button("eq-flatten", "Flatten", None, any, move |_, cx| {
            editor.update(cx, Self::flatten);
        });
        let controls = vec![
            add,
            flatten,
            tool(
                "eq-expand",
                "Expand",
                |profile, speaker| profile.scale_gains(speaker, EXPAND_RATIO),
                cx,
            ),
            tool(
                "eq-compress",
                "Compress",
                |profile, speaker| profile.scale_gains(speaker, COMPRESS_RATIO),
                cx,
            ),
            tool(
                "eq-raise-all",
                "Raise all",
                |profile, speaker| profile.offset_gains(speaker, GAIN_STEP_DB),
                cx,
            ),
            tool(
                "eq-lower-all",
                "Lower all",
                |profile, speaker| profile.offset_gains(speaker, -GAIN_STEP_DB),
                cx,
            ),
            tool(
                "eq-shift-down",
                "Shift left",
                |profile, speaker| profile.shift_gains(speaker, false),
                cx,
            ),
            tool(
                "eq-shift-up",
                "Shift right",
                |profile, speaker| profile.shift_gains(speaker, true),
                cx,
            ),
        ];
        div()
            .py(px(12.0))
            .border_b_1()
            .border_color(kit.palette.line)
            .child(kit.cluster(controls))
            .into_any_element()
    }

    /// The preamp's slider with its value.
    fn preamp(&self, gain: f32, palette: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let half = PREAMP_WIDTH / 2.0;
        let level = fraction_of(gain) * PREAMP_WIDTH;
        let rail = div()
            .id("eq-preamp")
            .relative()
            .w(px(PREAMP_WIDTH))
            .h(px(BAND_BUTTON))
            .cursor_pointer()
            .child(measure(&self.preamp_rail))
            .child(
                div()
                    .absolute()
                    .left(px(0.0))
                    .top(px((BAND_BUTTON - BAND_BAR_WIDTH) / 2.0))
                    .w(px(PREAMP_WIDTH))
                    .h(px(BAND_BAR_WIDTH))
                    .rounded(px(BAND_BAR_WIDTH / 2.0))
                    .bg(palette.bg4)
                    .child(
                        div()
                            .absolute()
                            .top(px(0.0))
                            .left(px(level.min(half)))
                            .w(px((level - half).abs().max(2.0)))
                            .h(px(BAND_BAR_WIDTH))
                            .rounded(px(BAND_BAR_WIDTH / 2.0))
                            .bg(palette.accent),
                    ),
            )
            .child(
                div()
                    .absolute()
                    .left(px(level - KNOB / 2.0))
                    .top(px((BAND_BUTTON - KNOB) / 2.0))
                    .size(px(KNOB))
                    .rounded_full()
                    .bg(palette.accent),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.start_preamp_drag(event, window, cx);
                }),
            );
        div()
            .flex()
            .items_center()
            .gap(px(12.0))
            .child(rail)
            .child(
                div()
                    .w(px(64.0))
                    .flex()
                    .justify_end()
                    .child(signed(gain, "dB")),
            )
            .into_any_element()
    }
}

impl Render for EqEditor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let store = self.store.clone();
        let kit = Kit {
            store: &store,
            palette: &palette,
            compact: false,
        };
        let profile = self.profile(cx);
        let bands = self.shown_bands(&profile);
        self.selected = self.selected.min(bands.len().saturating_sub(1));
        let selected = bands.get(self.selected).copied();
        self.sync_fields(&profile.name, selected.as_ref(), window, cx);
        let editor = cx.entity();
        let speaker = kit.pick(
            "eq-speaker",
            vec![
                (Speaker::Both, "Both speakers".into()),
                (Speaker::Left, "Left only".into()),
                (Speaker::Right, "Right only".into()),
            ],
            Some(&self.speaker),
            "Both speakers",
            move |speaker, cx| {
                editor.update(cx, |this, cx| this.choose_speaker(speaker, cx));
            },
            cx,
        );
        let columns: Vec<AnyElement> = bands
            .iter()
            .enumerate()
            .map(|(position, band)| self.band_column(position, band, &palette, cx))
            .collect();
        let curve = if columns.is_empty() {
            kit.note("No bands for this speaker alone yet. Add bands to shape it separately.")
        } else {
            div()
                .id("eq-bands")
                .flex()
                .gap(px(4.0))
                .py(px(8.0))
                .overflow_x_scroll()
                .track_scroll(&self.bands_scroll)
                .restrict_scroll_to_axis()
                .border_b_1()
                .border_color(palette.line)
                .children(columns)
                .into_any_element()
        };
        let values = selected.map(|band| self.band_values(&band, &kit, cx));
        let tools = self.tools(bands.len(), &kit, cx);
        let preamp = self.preamp(profile.preamp_db, &palette, cx);
        div()
            .relative()
            .w_full()
            .flex()
            .flex_col()
            .child(capture(
                cx.entity(),
                self.drag.is_some(),
                Self::dragged,
                Self::released,
            ))
            .child(kit.row(
                "Speakers",
                Some("Bands for one speaker add to those for both."),
                speaker,
            ))
            .child(curve)
            .children(values)
            .child(tools)
            .child(kit.row(
                "Preamp",
                Some("Lower it when boosted bands distort. Double-click a slider to reset it."),
                preamp,
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn typed_values_take_units_and_thousands() {
        assert_eq!(typed(" 1.5k "), Some(1_500.0));
        assert_eq!(typed("2 kHz"), Some(2_000.0));
        assert_eq!(typed("80 Hz"), Some(80.0));
        assert_eq!(typed("-3,5 dB"), Some(-3.5));
        assert_eq!(typed("+4"), Some(4.0));
        assert_eq!(typed("loud"), None);
        assert_eq!(typed("inf"), None);
        assert_eq!(typed(""), None);
    }

    #[test]
    fn bar_positions_and_gains_match() {
        for gain in [-30.0, -7.5, 0.0, 0.1, 12.3, 30.0] {
            assert!((gain_at(fraction_of(gain)) - gain).abs() < 0.01, "{gain}");
        }
    }

    #[test]
    fn labels_are_short() {
        assert_eq!(band_label(31.0), "31");
        assert_eq!(band_label(1_000.0), "1k");
        assert_eq!(band_label(2_650.0), "2.7k");
        assert_eq!(trimmed(-0.001, 2), "0");
        assert_eq!(trimmed(100.0, 0), "100");
    }

    #[test]
    fn presets_are_edited_as_custom_and_own_profiles_in_place() {
        let mut config = Config::default();
        config.dsp.active_profile = "Rock".to_owned();
        let rock = config.dsp.profile("Rock").cloned();
        edit_profile(&mut config, |profile| profile.preamp_db = -3.0);
        assert_eq!(config.dsp.active_profile, CUSTOM_PROFILE);
        assert_eq!(config.dsp.profile("Rock").cloned(), rock);
        assert!(config.dsp.rename_profile(CUSTOM_PROFILE, "Mine"));
        edit_profile(&mut config, |profile| profile.preamp_db = -4.0);
        assert_eq!(config.dsp.active_profile, "Mine");
        assert!(config.dsp.profile(CUSTOM_PROFILE).is_none());
    }
}
