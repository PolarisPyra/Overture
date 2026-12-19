//! Smart playlist presets, rule summaries, and the rule-editor modal dialog.

// Rust guideline compliant 2026-10-09

use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window,
    component::{
        input::{Input, InputEvent, InputState},
        menu::PopupMenuItem,
    },
    div, px,
};
use overture_library::{
    StoredSmartPlaylist,
    smart::{
        Condition, Field, FieldKind, Group, Limit, Match, Operator, Rule, SmartPlaylist, Sort,
        Value,
    },
};

use crate::{
    assets::{Icon, icon},
    components::{
        controls::{h2, select_dropdown},
        dialog::{self, Tone},
        tracklist::songs,
    },
    nav::{Route, Router},
    store::Store,
    theme::palette,
    tokens::{RADIUS, RADIUS_CARD, TEXT_SMALL},
    views::page::{icon_pill, segmented_pills},
};

/// Width of the smart playlist rule editor modal.
const SMART_DIALOG_WIDTH: f32 = 580.0;

#[derive(Debug, Clone, Copy)]
pub(super) enum SmartPreset {
    RecentlyAdded,
    TopRated,
    MostPlayed,
    Unplayed,
}

pub(super) fn preset_definition(preset: SmartPreset) -> SmartPlaylist {
    match preset {
        SmartPreset::RecentlyAdded => SmartPlaylist {
            rules: Group::all(vec![
                Rule::new(Field::DateAdded, Operator::InLast(30)).into(),
            ]),
            sort: Some(Sort::Descending(Field::DateAdded)),
            limit: Some(Limit::Tracks(100)),
        },
        SmartPreset::TopRated => SmartPlaylist {
            rules: Group::all(vec![
                Rule::new(Field::Rating, Operator::Greater(7.0)).into(),
            ]),
            sort: Some(Sort::Descending(Field::Rating)),
            limit: None,
        },
        SmartPreset::MostPlayed => SmartPlaylist {
            rules: Group::all(vec![
                Rule::new(Field::PlayCount, Operator::Greater(0.0)).into(),
            ]),
            sort: Some(Sort::Descending(Field::PlayCount)),
            limit: Some(Limit::Tracks(50)),
        },
        SmartPreset::Unplayed => SmartPlaylist {
            rules: Group::all(vec![
                Rule::new(Field::PlayCount, Operator::Is(Value::Number(0.0))).into(),
            ]),
            sort: Some(Sort::Random),
            limit: Some(Limit::Tracks(50)),
        },
    }
}

/// Human-readable one-line summary of a smart playlist's rules.
pub(super) fn summarize_smart(definition: &SmartPlaylist) -> String {
    let count = definition.rules.conditions.len();
    let mode = match definition.rules.matching {
        Match::All => "all",
        Match::Any => "any",
    };
    let mut parts = Vec::new();
    if count == 0 {
        parts.push("All library songs".to_owned());
    } else if count == 1
        && let Some(condition) = definition.rules.conditions.first()
    {
        parts.push(describe_condition(condition));
    } else {
        parts.push(format!("Matches {mode} of {count} rules"));
    }
    if let Some(Limit::Tracks(limit)) = definition.limit {
        parts.push(format!("limit {limit}"));
    }
    parts.join(" · ")
}

fn format_rule(rule: &Rule) -> String {
    let field = field_label(rule.field);
    match &rule.op {
        Operator::Is(value) => format!("{field} is {}", value_display(value)),
        Operator::IsNot(value) => format!("{field} is not {}", value_display(value)),
        Operator::Contains(text) => format!("{field} contains \"{text}\""),
        Operator::NotContains(text) => format!("{field} excludes \"{text}\""),
        Operator::StartsWith(text) => format!("{field} starts with \"{text}\""),
        Operator::EndsWith(text) => format!("{field} ends with \"{text}\""),
        Operator::Greater(n) => format!("{field} > {n}"),
        Operator::Less(n) => format!("{field} < {n}"),
        Operator::Between(a, b) => format!("{field} between {a} and {b}"),
        Operator::InLast(days) => format!("{field} in last {days}d"),
        Operator::NotInLast(days) => format!("{field} not in last {days}d"),
        Operator::IsTrue => format!("{field} is yes"),
        Operator::IsFalse => format!("{field} is no"),
    }
}

/// Whether the row editor shows `rule` exactly, so saving keeps it unchanged.
fn editable(rule: &Rule) -> bool {
    let (op, text) = OpKind::from_operator(&rule.op);
    OpKind::for_kind(rule.field.kind()).contains(&op)
        && op.to_operator(rule.field.kind(), &text) == rule.op
}

/// A sentence for any condition, nested groups included.
fn describe_condition(condition: &Condition) -> String {
    match condition {
        Condition::Rule(rule) => describe_rule(rule),
        Condition::Group(group) => {
            // A saved search word: the same text looked for in several fields.
            let words: Vec<(&str, Field)> = group
                .conditions
                .iter()
                .filter_map(|condition| match condition {
                    Condition::Rule(Rule {
                        field,
                        op: Operator::Contains(text),
                    }) => Some((text.as_str(), *field)),
                    _ => None,
                })
                .collect();
            if group.matching == Match::Any
                && words.len() == group.conditions.len()
                && words.len() > 1
                && words.iter().all(|(text, _)| *text == words[0].0)
            {
                let fields: Vec<&str> =
                    words.iter().map(|(_, field)| field_label(*field)).collect();
                return format!("{} contains \"{}\"", fields.join(", "), words[0].0);
            }
            // Played longer ago than N days: not recently, but at some time.
            if let [
                Condition::Rule(Rule {
                    field,
                    op: Operator::NotInLast(days),
                }),
                Condition::Rule(Rule {
                    op: Operator::Greater(floor),
                    ..
                }),
            ] = group.conditions.as_slice()
                && group.matching == Match::All
                && *floor == f64::NEG_INFINITY
            {
                return format!("{} more than {days} days ago", field_label(*field));
            }
            let joiner = match group.matching {
                Match::All => " and ",
                Match::Any => " or ",
            };
            let parts: Vec<String> = group.conditions.iter().map(describe_condition).collect();
            format!("({})", parts.join(joiner))
        }
    }
}

/// [`format_rule`], with dates as dates and open ranges as comparisons.
fn describe_rule(rule: &Rule) -> String {
    let field = field_label(rule.field);
    if rule.field.kind() != FieldKind::Date {
        return match rule.op {
            Operator::Between(low, high) if high == f64::INFINITY => format!("{field} ≥ {low}"),
            Operator::Between(low, high) if low == f64::NEG_INFINITY => format!("{field} ≤ {high}"),
            _ => format_rule(rule),
        };
    }
    #[expect(
        clippy::cast_possible_truncation,
        reason = "timestamps are whole seconds"
    )]
    let day = |seconds: f64| crate::components::song_table::date(seconds as i64);
    match rule.op {
        Operator::NotInLast(u32::MAX) => format!("{field} never"),
        Operator::Between(low, high) if high == f64::INFINITY => {
            format!("{field} on or after {}", day(low))
        }
        Operator::Between(low, high) if low == f64::NEG_INFINITY => {
            format!("{field} on or before {}", day(high))
        }
        Operator::Between(low, high) => format!("{field} from {} to {}", day(low), day(high)),
        Operator::Greater(at) => format!("{field} after {}", day(at)),
        Operator::Less(at) => format!("{field} before {}", day(at)),
        _ => format_rule(rule),
    }
}

fn value_display(value: &Value) -> String {
    match value {
        Value::Number(n) => n.to_string(),
        Value::Text(text) => text.clone(),
    }
}

/// Operator kind for the rule editor UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OpKind {
    Contains,
    NotContains,
    Is,
    IsNot,
    StartsWith,
    EndsWith,
    Greater,
    Less,
    InLast,
    NotInLast,
    IsTrue,
    IsFalse,
}

impl OpKind {
    const fn label(self) -> &'static str {
        match self {
            Self::Contains => "contains",
            Self::NotContains => "does not contain",
            Self::Is => "is",
            Self::IsNot => "is not",
            Self::StartsWith => "starts with",
            Self::EndsWith => "ends with",
            Self::Greater => "is greater than",
            Self::Less => "is less than",
            Self::InLast => "in the last (days)",
            Self::NotInLast => "not in the last (days)",
            Self::IsTrue => "is yes",
            Self::IsFalse => "is no",
        }
    }

    const fn takes_input(self) -> bool {
        !matches!(self, Self::IsTrue | Self::IsFalse)
    }

    const fn for_kind(kind: FieldKind) -> &'static [Self] {
        match kind {
            FieldKind::Text => &[
                Self::Contains,
                Self::NotContains,
                Self::Is,
                Self::IsNot,
                Self::StartsWith,
                Self::EndsWith,
            ],
            FieldKind::Number => &[Self::Greater, Self::Less, Self::Is, Self::IsNot],
            FieldKind::Date => &[Self::InLast, Self::NotInLast],
            FieldKind::Flag => &[Self::IsTrue, Self::IsFalse],
        }
    }

    const fn default_for(kind: FieldKind) -> Self {
        match kind {
            FieldKind::Text => Self::Contains,
            FieldKind::Number => Self::Greater,
            FieldKind::Date => Self::InLast,
            FieldKind::Flag => Self::IsTrue,
        }
    }

    fn from_operator(op: &Operator) -> (Self, String) {
        match op {
            Operator::Contains(v) => (Self::Contains, v.clone()),
            Operator::NotContains(v) => (Self::NotContains, v.clone()),
            Operator::Is(v) => (Self::Is, value_display(v)),
            Operator::IsNot(v) => (Self::IsNot, value_display(v)),
            Operator::StartsWith(v) => (Self::StartsWith, v.clone()),
            Operator::EndsWith(v) => (Self::EndsWith, v.clone()),
            Operator::Greater(v) => (Self::Greater, v.to_string()),
            Operator::Less(v) => (Self::Less, v.to_string()),
            Operator::Between(a, _) => (Self::Greater, a.to_string()),
            Operator::InLast(d) => (Self::InLast, d.to_string()),
            Operator::NotInLast(d) => (Self::NotInLast, d.to_string()),
            Operator::IsTrue => (Self::IsTrue, String::new()),
            Operator::IsFalse => (Self::IsFalse, String::new()),
        }
    }

    fn to_operator(self, kind: FieldKind, raw: &str) -> Operator {
        let trimmed = raw.trim();
        let number = trimmed.parse::<f64>().unwrap_or(0.0);
        let days = trimmed.parse::<u32>().unwrap_or(30);
        match self {
            Self::Contains => Operator::Contains(trimmed.to_owned()),
            Self::NotContains => Operator::NotContains(trimmed.to_owned()),
            Self::Is => match kind {
                FieldKind::Number => Operator::Is(Value::Number(number)),
                _ => Operator::Is(Value::Text(trimmed.to_owned())),
            },
            Self::IsNot => match kind {
                FieldKind::Number => Operator::IsNot(Value::Number(number)),
                _ => Operator::IsNot(Value::Text(trimmed.to_owned())),
            },
            Self::StartsWith => Operator::StartsWith(trimmed.to_owned()),
            Self::EndsWith => Operator::EndsWith(trimmed.to_owned()),
            Self::Greater => Operator::Greater(number),
            Self::Less => Operator::Less(number),
            Self::InLast => Operator::InLast(days),
            Self::NotInLast => Operator::NotInLast(days),
            Self::IsTrue => Operator::IsTrue,
            Self::IsFalse => Operator::IsFalse,
        }
    }
}

/// Common fields offered in the smart playlist rule editor.
const EDITOR_FIELDS: [Field; 15] = [
    Field::Genre,
    Field::Artist,
    Field::Album,
    Field::Title,
    Field::Composer,
    Field::Year,
    Field::Rating,
    Field::PlayCount,
    Field::SkipCount,
    Field::Favorite,
    Field::DateAdded,
    Field::LastPlayed,
    Field::Duration,
    Field::Format,
    Field::HasLyrics,
];

const fn field_label(field: Field) -> &'static str {
    match field {
        Field::Title => "Title",
        Field::Artist => "Artist",
        Field::Album => "Album",
        Field::AlbumArtist => "Album artist",
        Field::Composer => "Composer",
        Field::Genre => "Genre",
        Field::Year => "Year",
        Field::Rating => "Rating (0-10)",
        Field::PlayCount => "Plays",
        Field::SkipCount => "Skips",
        Field::LastPlayed => "Last played",
        Field::DateAdded => "Date added",
        Field::Duration => "Duration (s)",
        Field::Favorite => "Favorite",
        Field::Bitrate => "Bitrate",
        Field::SampleRate => "Sample rate",
        Field::BitDepth => "Bit depth",
        Field::Format => "Format",
        Field::Path => "Path",
        Field::Folder => "Folder",
        Field::Provider => "Provider",
        Field::OfflineCached => "Offline cached",
        Field::Comment => "Comment",
        Field::Bpm => "BPM",
        Field::TrackNumber => "Track #",
        Field::DiscNumber => "Disc #",
        Field::HasLyrics => "Has lyrics",
        Field::Compilation => "Compilation",
    }
}

/// Sort choices in the smart playlist editor.
const SORT_CHOICES: [(&str, Option<Sort>); 8] = [
    ("Library order", None),
    ("Most played", Some(Sort::Descending(Field::PlayCount))),
    ("Recently added", Some(Sort::Descending(Field::DateAdded))),
    ("Highest rated", Some(Sort::Descending(Field::Rating))),
    ("Newest release", Some(Sort::Descending(Field::Year))),
    ("Title (A-Z)", Some(Sort::Ascending(Field::Title))),
    ("Artist (A-Z)", Some(Sort::Ascending(Field::Artist))),
    ("Random", Some(Sort::Random)),
];

struct RuleDraft {
    id: usize,
    field: Field,
    op: OpKind,
    value: Entity<InputState>,
}

/// Modal dialog for creating or editing a smart playlist.
pub(super) struct SmartPlaylistDialog {
    store: Entity<Store>,
    router: Entity<Router>,
    editing_id: Option<i64>,
    name: Entity<InputState>,
    matching: Match,
    rules: Vec<RuleDraft>,
    /// Conditions shown read-only, by id: nested groups and rules the row
    /// editor cannot express, such as those a saved search makes.
    fixed: Vec<(usize, Condition)>,
    next_rule_id: usize,
    sort: Option<Sort>,
    limit: Entity<InputState>,
    focus: FocusHandle,
}

impl SmartPlaylistDialog {
    pub(super) fn open_new(
        store: Entity<Store>,
        router: Entity<Router>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let initial = SmartPlaylist {
            rules: Group::all(vec![
                Rule::new(Field::Genre, Operator::Contains(String::new())).into(),
            ]),
            sort: Some(Sort::Descending(Field::PlayCount)),
            limit: None,
        };
        let dialog =
            cx.new(|cx| Self::new(store, router, None, String::new(), &initial, window, cx));
        dialog::open(dialog, cx);
    }

    pub(super) fn open_edit(
        store: Entity<Store>,
        router: Entity<Router>,
        existing: StoredSmartPlaylist,
        window: &mut Window,
        cx: &mut App,
    ) {
        let dialog = cx.new(|cx| {
            Self::new(
                store,
                router,
                Some(existing.id),
                existing.name,
                &existing.definition,
                window,
                cx,
            )
        });
        dialog::open(dialog, cx);
    }

    fn new(
        store: Entity<Store>,
        router: Entity<Router>,
        editing_id: Option<i64>,
        initial_name: String,
        definition: &SmartPlaylist,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Smart playlist name")
                .default_value(initial_name)
        });
        let limit_text = match definition.limit {
            Some(Limit::Tracks(n)) => n.to_string(),
            _ => String::new(),
        };
        let limit = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("No limit")
                .default_value(limit_text)
        });
        cx.subscribe_in(&name, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save(cx);
            } else if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        cx.subscribe_in(&limit, window, |_, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        })
        .detach();
        name.update(cx, |input, cx| {
            input.focus(window, cx);
            input.select_all(window, cx);
        });

        let mut rules = Vec::new();
        let mut fixed = Vec::new();
        let mut next_rule_id = 1;
        for condition in &definition.rules.conditions {
            // Rules the editor cannot show exactly, and nested groups, are kept
            // as they are rather than rewritten into something else.
            match condition {
                Condition::Rule(rule) if editable(rule) => {
                    let (op, value_text) = OpKind::from_operator(&rule.op);
                    let value = make_rule_input(value_text, window, cx);
                    rules.push(RuleDraft {
                        id: next_rule_id,
                        field: rule.field,
                        op,
                        value,
                    });
                }
                other => fixed.push((next_rule_id, other.clone())),
            }
            next_rule_id += 1;
        }
        if rules.is_empty() && fixed.is_empty() {
            let value = make_rule_input(String::new(), window, cx);
            rules.push(RuleDraft {
                id: next_rule_id,
                field: Field::Genre,
                op: OpKind::Contains,
                value,
            });
            next_rule_id += 1;
        }

        Self {
            store,
            router,
            editing_id,
            name,
            matching: definition.rules.matching,
            rules,
            fixed,
            next_rule_id,
            sort: definition.sort,
            limit,
            focus: cx.focus_handle(),
        }
    }

    fn build_definition(&self, cx: &App) -> SmartPlaylist {
        let conditions: Vec<Condition> = self
            .rules
            .iter()
            .map(|draft| {
                let raw = draft.value.read(cx).value().to_string();
                Rule::new(draft.field, draft.op.to_operator(draft.field.kind(), &raw)).into()
            })
            .chain(self.fixed.iter().map(|(_, condition)| condition.clone()))
            .collect();
        let limit = self
            .limit
            .read(cx)
            .value()
            .trim()
            .parse::<usize>()
            .ok()
            .filter(|&n| n > 0)
            .map(Limit::Tracks);
        SmartPlaylist {
            rules: Group {
                matching: self.matching,
                conditions,
            },
            sort: self.sort,
            limit,
        }
    }

    fn add_rule(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let id = self.next_rule_id;
        self.next_rule_id += 1;
        let value = make_rule_input(String::new(), window, cx);
        self.rules.push(RuleDraft {
            id,
            field: Field::Artist,
            op: OpKind::Contains,
            value,
        });
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let name = self.name.read(cx).value().trim().to_owned();
        if name.is_empty() {
            return;
        }
        let definition = self.build_definition(cx);
        let editing_id = self.editing_id;
        let store = self.store.clone();
        let router = self.router.clone();
        dialog::close(cx);
        match editing_id {
            Some(id) => {
                store.update(cx, |store, cx| {
                    store.update_smart_playlist(id, &name, &definition, cx);
                });
            }
            None => {
                let created = store.update(cx, |store, cx| {
                    store.create_smart_playlist(&name, &definition, cx)
                });
                if let Some(id) = created {
                    router.update(cx, |router, cx| {
                        router.go(Route::SmartPlaylist(id), cx);
                    });
                }
            }
        }
    }
}

fn make_rule_input(
    initial: String,
    window: &mut Window,
    cx: &mut Context<SmartPlaylistDialog>,
) -> Entity<InputState> {
    let input = cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder("Value")
            .default_value(initial)
    });
    cx.subscribe_in(&input, window, |_, _, event: &InputEvent, _, cx| {
        if matches!(event, InputEvent::Change) {
            cx.notify();
        }
    })
    .detach();
    input
}

impl Render for SmartPlaylistDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = palette(cx);
        let definition = self.build_definition(cx);
        let match_count = self.store.read(cx).evaluate_smart(&definition, 1).len();
        let this = cx.entity();

        let match_entity = this.clone();
        let match_items: [(SharedString, Match); 2] = [
            ("Match all".into(), Match::All),
            ("Match any".into(), Match::Any),
        ];

        let rule_rows: Vec<AnyElement> = self
            .rules
            .iter()
            .enumerate()
            .map(|(idx, draft)| {
                let rule_id = draft.id;
                let field = draft.field;
                let op = draft.op;
                let field_entity = this.clone();
                let op_entity = this.clone();
                let remove_entity = this.clone();
                let can_remove = self.rules.len() + self.fixed.len() > 1;
                let hover = palette.bg4;

                let field_btn = select_dropdown(
                    ("smart-field", rule_id),
                    field_label(field),
                    10.0,
                    &palette,
                    cx,
                    move |mut menu, _, _| {
                        for option in EDITOR_FIELDS {
                            let entity = field_entity.clone();
                            menu = menu.item(
                                PopupMenuItem::new(field_label(option))
                                    .checked(option == field)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |dialog, cx| {
                                            if let Some(rule) =
                                                dialog.rules.iter_mut().find(|r| r.id == rule_id)
                                            {
                                                let old_kind = rule.field.kind();
                                                rule.field = option;
                                                if option.kind() != old_kind {
                                                    rule.op = OpKind::default_for(option.kind());
                                                }
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                        menu
                    },
                );

                let ops = OpKind::for_kind(field.kind());
                let op_btn = select_dropdown(
                    ("smart-op", rule_id),
                    op.label(),
                    10.0,
                    &palette,
                    cx,
                    move |mut menu, _, _| {
                        for &option in ops {
                            let entity = op_entity.clone();
                            menu = menu.item(
                                PopupMenuItem::new(option.label())
                                    .checked(option == op)
                                    .on_click(move |_, _, cx| {
                                        entity.update(cx, |dialog, cx| {
                                            if let Some(rule) =
                                                dialog.rules.iter_mut().find(|r| r.id == rule_id)
                                            {
                                                rule.op = option;
                                                cx.notify();
                                            }
                                        });
                                    }),
                            );
                        }
                        menu
                    },
                );

                let value_box = op.takes_input().then(|| {
                    div()
                        .flex_1()
                        .min_w(px(80.0))
                        .h(px(36.0))
                        .px(px(10.0))
                        .flex()
                        .items_center()
                        .rounded(px(RADIUS))
                        .bg(palette.bg3)
                        .border_1()
                        .border_color(palette.line)
                        .child(Input::new(&draft.value).appearance(false))
                });

                div()
                    .flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(field_btn)
                    .child(op_btn)
                    .children(value_box)
                    .children(can_remove.then(|| {
                        div()
                            .id(("smart-remove-rule", idx))
                            .size(px(32.0))
                            .flex_none()
                            .rounded_full()
                            .flex()
                            .items_center()
                            .justify_center()
                            .cursor_pointer()
                            .hover(move |style| style.bg(hover))
                            .on_click(move |_, _, cx| {
                                remove_entity.update(cx, |dialog, cx| {
                                    dialog.rules.retain(|r| r.id != rule_id);
                                    cx.notify();
                                });
                            })
                            .child(icon(Icon::Trash, 14.0, palette.fg2))
                    }))
                    .into_any_element()
            })
            .collect();

        let fixed_rows = self.fixed.iter().map(|(fixed_id, condition)| {
            let fixed_id = *fixed_id;
            let remove_entity = this.clone();
            let hover = palette.bg4;
            div()
                .flex()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w(px(0.0))
                        .min_h(px(36.0))
                        .px(px(12.0))
                        .py(px(8.0))
                        .flex()
                        .items_center()
                        .rounded(px(RADIUS))
                        .bg(palette.bg3)
                        .border_1()
                        .border_color(palette.line)
                        .text_size(crate::layout::font(TEXT_SMALL))
                        .child(describe_condition(condition)),
                )
                .child(
                    div()
                        .id(("smart-remove-fixed", fixed_id))
                        .size(px(32.0))
                        .flex_none()
                        .rounded_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(move |_, _, cx| {
                            remove_entity.update(cx, |dialog, cx| {
                                dialog.fixed.retain(|(id, _)| *id != fixed_id);
                                cx.notify();
                            });
                        })
                        .child(icon(Icon::Trash, 14.0, palette.fg2)),
                )
                .into_any_element()
        });
        let rule_rows: Vec<AnyElement> = rule_rows.into_iter().chain(fixed_rows).collect();

        let sort_label = SORT_CHOICES
            .iter()
            .find(|(_, choice)| *choice == self.sort)
            .map_or("Custom", |(label, _)| *label);
        let sort_entity = this.clone();
        let current_sort = self.sort;
        let sort_btn = select_dropdown(
            "smart-sort",
            format!("Order: {sort_label}"),
            12.0,
            &palette,
            cx,
            move |mut menu, _, _| {
                for &(label, choice) in &SORT_CHOICES {
                    let entity = sort_entity.clone();
                    menu = menu.item(
                        PopupMenuItem::new(label)
                            .checked(choice == current_sort)
                            .on_click(move |_, _, cx| {
                                entity.update(cx, |dialog, cx| {
                                    dialog.sort = choice;
                                    cx.notify();
                                });
                            }),
                    );
                }
                menu
            },
        );

        let title = if self.editing_id.is_some() {
            "Edit smart playlist"
        } else {
            "New smart playlist"
        };
        let confirm = if self.editing_id.is_some() {
            "Save"
        } else {
            "Create"
        };

        let body = div()
            .flex()
            .flex_col()
            .gap(px(14.0))
            .child(dialog::field("Name", &self.name, &palette))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(segmented_pills(
                        "smart-match",
                        &match_items,
                        self.matching,
                        move |matching, cx| {
                            match_entity.update(cx, |dialog, cx| {
                                dialog.matching = matching;
                                cx.notify();
                            });
                        },
                        &palette,
                    ))
                    .child(
                        div()
                            .text_size(crate::layout::font(TEXT_SMALL))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(palette.accent)
                            .child(format!("Matches {}", songs(match_count))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(8.0))
                    .children(rule_rows)
                    .child(
                        div().pt(px(2.0)).flex().child(
                            icon_pill("smart-add-rule", Icon::Plus, "Add rule", false, &palette)
                                .h(px(34.0))
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.add_rule(window, cx);
                                })),
                        ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(10.0))
                    .child(sort_btn)
                    .child(
                        div()
                            .flex_1()
                            .h(px(36.0))
                            .px(px(10.0))
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .rounded(px(RADIUS))
                            .bg(palette.bg3)
                            .border_1()
                            .border_color(palette.line)
                            .child(
                                div()
                                    .text_size(crate::layout::font(TEXT_SMALL))
                                    .text_color(palette.fg2)
                                    .child("Limit:"),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .child(Input::new(&self.limit).appearance(false)),
                            ),
                    ),
            );

        let buttons = vec![
            dialog::button("smart-cancel", "Cancel", Tone::Quiet, &palette)
                .on_click(|_, _, cx| dialog::close(cx))
                .into_any_element(),
            dialog::button("smart-save", confirm, Tone::Primary, &palette)
                .on_click(cx.listener(|this, _, _, cx| this.save(cx)))
                .into_any_element(),
        ];

        div()
            .track_focus(&self.focus)
            .on_key_down(dialog::escape_closes)
            .child(
                div()
                    .w(px(SMART_DIALOG_WIDTH))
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
                    .child(div().flex().justify_end().gap(px(10.0)).children(buttons)),
            )
    }
}

#[cfg(test)]
mod tests {
    use overture_library::{Library, Track, TrackId, smart::Context as SmartContext};

    use super::*;

    #[test]
    fn saved_searches_read_as_sentences_and_stay_fixed() {
        let definition =
            overture_library::query_definition("halo year:1990..1999 played:>6m").expect("a query");
        let described: Vec<String> = definition
            .rules
            .conditions
            .iter()
            .map(describe_condition)
            .collect();
        assert_eq!(
            described[0],
            "Title, Artist, Album, Album artist, Composer contains \"halo\""
        );
        assert_eq!(described[1], "Year between 1990 and 1999");
        assert_eq!(described[2], "Last played more than 180 days ago");
        let editable_count = definition
            .rules
            .conditions
            .iter()
            .filter(|condition| matches!(condition, Condition::Rule(rule) if editable(rule)))
            .count();
        assert_eq!(editable_count, 0, "ranges and groups stay read-only");
        let plain = Rule::new(Field::Year, Operator::Greater(2000.0));
        assert!(editable(&plain));
    }

    #[test]
    fn summarize_smart_describes_single_and_multiple_rules() {
        let single = preset_definition(SmartPreset::TopRated);
        assert_eq!(summarize_smart(&single), "Rating (0-10) > 7");

        let multi = SmartPlaylist {
            rules: Group::any(vec![
                Rule::new(Field::Genre, Operator::Contains("jazz".into())).into(),
                Rule::new(Field::Favorite, Operator::IsTrue).into(),
            ]),
            sort: None,
            limit: Some(Limit::Tracks(25)),
        };
        assert_eq!(summarize_smart(&multi), "Matches any of 2 rules · limit 25");
    }

    #[test]
    fn smart_presets_evaluate_expected_tracks() {
        let now = 1_750_000_000_i64;
        let library = Library::new(vec![
            Track {
                id: TrackId(1),
                title: "New Favorite".into(),
                artist: "A".into(),
                album: "Alb".into(),
                album_artist: "A".into(),
                track_no: Some(1),
                added_at: now - 3600,
                rating: Some(10),
                play_count: 25,
                ..Track::default()
            },
            Track {
                id: TrackId(2),
                title: "Old Unplayed".into(),
                artist: "A".into(),
                album: "Alb".into(),
                album_artist: "A".into(),
                track_no: Some(2),
                added_at: now - 90 * 86_400,
                rating: Some(4),
                play_count: 0,
                ..Track::default()
            },
        ]);
        let context = SmartContext {
            now,
            offline: None,
            seed: 1,
        };
        assert_eq!(
            preset_definition(SmartPreset::RecentlyAdded).evaluate(&library, &context),
            vec![TrackId(1)]
        );
        assert_eq!(
            preset_definition(SmartPreset::TopRated).evaluate(&library, &context),
            vec![TrackId(1)]
        );
        assert_eq!(
            preset_definition(SmartPreset::MostPlayed).evaluate(&library, &context),
            vec![TrackId(1)]
        );
        assert_eq!(
            preset_definition(SmartPreset::Unplayed).evaluate(&library, &context),
            vec![TrackId(2)]
        );
    }
}
