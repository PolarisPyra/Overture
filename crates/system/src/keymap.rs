//! Remappable keyboard shortcuts: actions, keystrokes, defaults and conflicts.
//!
//! An [`Action`] is something a shortcut can do; a [`Keystroke`] is a key with
//! modifiers in GPUI's notation (`"ctrl-shift-right"`, `"cmd-,"`, `"space"`).
//! A [`Keymap`] binds each action to at most one keystroke. It starts from
//! [`Keymap::defaults`] for the platform (Command on macOS, Control
//! elsewhere) and applies the user's overrides from
//! [`crate::settings::ShortcutSettings::bindings`], which store only the
//! differences from the defaults.
//!
//! Keystrokes parse case-insensitively, accept `-` or `+` between parts and
//! common aliases (`Control`, `Option`, `Super`, `Esc`, `Return`), and always
//! format in canonical GPUI order: `ctrl-alt-shift-cmd-fn-key`.
//!
//! ```
//! use overture_system::keymap::{Action, Keymap, Keystroke, Platform};
//!
//! let mut keymap = Keymap::defaults(Platform::Other);
//! let stroke: Keystroke = "Ctrl+Shift+P".parse().unwrap();
//! assert_eq!(stroke.to_string(), "ctrl-shift-p");
//! let clashes = keymap.set(Action::NowPlaying, Some(stroke));
//! assert!(clashes.is_empty());
//! ```

// Rust guideline compliant 2026-10-09

use std::{backtrace::Backtrace, collections::BTreeMap, fmt, str::FromStr};

use serde::{Deserialize, Serialize};

use crate::settings::ShortcutSettings;

/// Which platform's conventions the defaults and labels follow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    /// macOS: Command is the primary modifier.
    Mac,
    /// Linux, Windows and others: Control is the primary modifier.
    Other,
}

impl Platform {
    /// The platform Overture is running on.
    #[must_use]
    pub fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::Mac
        } else {
            Self::Other
        }
    }
}

/// Something a keyboard shortcut can do.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum Action {
    /// Play or pause.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track, or restart the current one.
    Previous,
    /// Five seconds forward.
    SeekForward,
    /// Five seconds back.
    SeekBack,
    /// Thirty seconds forward.
    SeekForwardLong,
    /// Thirty seconds back.
    SeekBackLong,
    /// Volume up a step.
    VolumeUp,
    /// Volume down a step.
    VolumeDown,
    /// Mute or unmute.
    Mute,
    /// Toggle shuffle.
    Shuffle,
    /// Cycle the repeat mode.
    Repeat,
    /// Mark A, then B, then stop repeating that stretch.
    AbRepeat,
    /// Like or unlike the current track.
    Like,
    /// Rate the current track with 1 to 5 stars.
    Rate(u8),
    /// Focus the search field.
    Search,
    /// Go back in navigation history.
    Back,
    /// Go forward in navigation history.
    Forward,
    /// Show or hide the queue.
    ToggleQueue,
    /// Show or hide lyrics.
    ToggleLyrics,
    /// Switch between the main window and the mini player.
    ToggleMiniPlayer,
    /// Open the now-playing screen.
    NowPlaying,
    /// Open the sleep timer.
    SleepTimer,
    /// Open the 1st to 9th visible sidebar page.
    FocusPage(u8),
    /// Quit Overture.
    Quit,
}

/// Actions without a number, in menu order.
const PLAIN_ACTIONS: [Action; 23] = [
    Action::PlayPause,
    Action::Next,
    Action::Previous,
    Action::SeekForward,
    Action::SeekBack,
    Action::SeekForwardLong,
    Action::SeekBackLong,
    Action::VolumeUp,
    Action::VolumeDown,
    Action::Mute,
    Action::Shuffle,
    Action::Repeat,
    Action::AbRepeat,
    Action::Like,
    Action::Search,
    Action::Back,
    Action::Forward,
    Action::ToggleQueue,
    Action::ToggleLyrics,
    Action::ToggleMiniPlayer,
    Action::NowPlaying,
    Action::SleepTimer,
    Action::Quit,
];

impl Action {
    /// Every valid action: plain ones, then ratings 1 to 5, then pages 1 to 9.
    #[must_use]
    pub fn all() -> Vec<Self> {
        PLAIN_ACTIONS
            .into_iter()
            .chain((1..=5).map(Self::Rate))
            .chain((1..=9).map(Self::FocusPage))
            .collect()
    }

    /// Whether the action is one of [`Action::all`]; numbers must be in range.
    #[must_use]
    pub fn is_valid(self) -> bool {
        match self {
            Self::Rate(stars) => (1..=5).contains(&stars),
            Self::FocusPage(page) => (1..=9).contains(&page),
            _ => true,
        }
    }

    /// The stable identifier stored in settings, such as `"play_pause"` or `"rate_3"`.
    #[must_use]
    pub fn id(self) -> String {
        let plain = match self {
            Self::PlayPause => "play_pause",
            Self::Next => "next",
            Self::Previous => "previous",
            Self::SeekForward => "seek_forward",
            Self::SeekBack => "seek_back",
            Self::SeekForwardLong => "seek_forward_long",
            Self::SeekBackLong => "seek_back_long",
            Self::VolumeUp => "volume_up",
            Self::VolumeDown => "volume_down",
            Self::Mute => "mute",
            Self::Shuffle => "shuffle",
            Self::Repeat => "repeat",
            Self::AbRepeat => "ab_repeat",
            Self::Like => "like",
            Self::Search => "search",
            Self::Back => "back",
            Self::Forward => "forward",
            Self::ToggleQueue => "toggle_queue",
            Self::ToggleLyrics => "toggle_lyrics",
            Self::ToggleMiniPlayer => "toggle_mini_player",
            Self::NowPlaying => "now_playing",
            Self::SleepTimer => "sleep_timer",
            Self::Quit => "quit",
            Self::Rate(stars) => return format!("rate_{stars}"),
            Self::FocusPage(page) => return format!("focus_page_{page}"),
        };
        plain.to_owned()
    }

    /// The action with identifier `id`, or `None` when there is none.
    #[must_use]
    pub fn from_id(id: &str) -> Option<Self> {
        if let Some(stars) = id.strip_prefix("rate_") {
            return stars.parse().ok().map(Self::Rate).filter(|a| a.is_valid());
        }
        if let Some(page) = id.strip_prefix("focus_page_") {
            return page
                .parse()
                .ok()
                .map(Self::FocusPage)
                .filter(|a| a.is_valid());
        }
        PLAIN_ACTIONS.into_iter().find(|action| action.id() == id)
    }

    /// The name shown in the shortcuts editor.
    #[must_use]
    pub fn label(self) -> String {
        let plain = match self {
            Self::PlayPause => "Play / pause",
            Self::Next => "Next track",
            Self::Previous => "Previous track",
            Self::SeekForward => "Forward 5 seconds",
            Self::SeekBack => "Back 5 seconds",
            Self::SeekForwardLong => "Forward 30 seconds",
            Self::SeekBackLong => "Back 30 seconds",
            Self::VolumeUp => "Volume up",
            Self::VolumeDown => "Volume down",
            Self::Mute => "Mute",
            Self::Shuffle => "Shuffle",
            Self::Repeat => "Repeat mode",
            Self::AbRepeat => "Repeat A–B",
            Self::Like => "Like",
            Self::Search => "Search",
            Self::Back => "Go back",
            Self::Forward => "Go forward",
            Self::ToggleQueue => "Show queue",
            Self::ToggleLyrics => "Show lyrics",
            Self::ToggleMiniPlayer => "Mini player",
            Self::NowPlaying => "Now playing",
            Self::SleepTimer => "Sleep timer",
            Self::Quit => "Quit",
            Self::Rate(stars) => {
                return if stars == 1 {
                    "Rate 1 star".to_owned()
                } else {
                    format!("Rate {stars} stars")
                };
            }
            Self::FocusPage(page) => return format!("Open page {page}"),
        };
        plain.to_owned()
    }

    /// Signed seek distance in seconds for the seek actions.
    #[must_use]
    pub fn seek_secs(self) -> Option<i32> {
        match self {
            Self::SeekForward => Some(5),
            Self::SeekBack => Some(-5),
            Self::SeekForwardLong => Some(30),
            Self::SeekBackLong => Some(-30),
            _ => None,
        }
    }
}

impl fmt::Display for Action {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.id())
    }
}

impl From<Action> for String {
    fn from(action: Action) -> Self {
        action.id()
    }
}

impl TryFrom<String> for Action {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        Self::from_id(&id).ok_or_else(|| format!("unknown action `{id}`"))
    }
}

/// Why a keystroke string was rejected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ParseErrorKind {
    Empty,
    UnknownModifier,
    MissingKey,
    UnknownKey,
    UnknownAction,
}

/// A keystroke string or shortcut override could not be understood.
#[derive(Debug)]
pub struct KeystrokeError {
    kind: ParseErrorKind,
    input: String,
    backtrace: Backtrace,
}

impl KeystrokeError {
    fn new(kind: ParseErrorKind, input: &str) -> Self {
        Self {
            kind,
            input: input.to_owned(),
            backtrace: Backtrace::capture(),
        }
    }

    /// The text that was rejected.
    #[must_use]
    pub fn input(&self) -> &str {
        &self.input
    }

    /// Whether the override named an action this version does not know.
    #[must_use]
    pub fn is_unknown_action(&self) -> bool {
        self.kind == ParseErrorKind::UnknownAction
    }
}

impl fmt::Display for KeystrokeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let reason = match self.kind {
            ParseErrorKind::Empty => "empty keystroke",
            ParseErrorKind::UnknownModifier => "unknown modifier in keystroke",
            ParseErrorKind::MissingKey => "keystroke has modifiers but no key",
            ParseErrorKind::UnknownKey => "unknown key in keystroke",
            ParseErrorKind::UnknownAction => "unknown shortcut action",
        };
        write!(f, "{reason}: `{}`\n{}", self.input, self.backtrace)
    }
}

impl std::error::Error for KeystrokeError {}

/// Modifier keys held with a keystroke.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Default)]
pub struct Modifiers {
    /// Control.
    pub control: bool,
    /// Alt, Option on macOS.
    pub alt: bool,
    /// Shift.
    pub shift: bool,
    /// Command on macOS, Super/Windows elsewhere.
    pub platform: bool,
    /// The Fn key.
    pub function: bool,
}

/// Named keys accepted besides single characters and F1 to F24.
const NAMED_KEYS: [&str; 15] = [
    "space",
    "enter",
    "escape",
    "backspace",
    "delete",
    "insert",
    "tab",
    "home",
    "end",
    "pageup",
    "pagedown",
    "left",
    "right",
    "up",
    "down",
];

/// A key with modifiers, such as `ctrl-shift-right`.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Keystroke {
    modifiers: Modifiers,
    key: String,
}

impl Keystroke {
    /// A keystroke of `key` with `modifiers`.
    ///
    /// # Errors
    ///
    /// Returns an error when `key` is not a single character, F1 to F24 or one
    /// of the named keys (`space`, `enter`, arrows, ...).
    pub fn new(modifiers: Modifiers, key: &str) -> Result<Self, KeystrokeError> {
        let key = normalize_key(key)
            .ok_or_else(|| KeystrokeError::new(ParseErrorKind::UnknownKey, key))?;
        Ok(Self { modifiers, key })
    }

    /// The modifiers.
    #[must_use]
    pub fn modifiers(&self) -> Modifiers {
        self.modifiers
    }

    /// The key in GPUI's lowercase notation, such as `"right"` or `"k"`.
    #[must_use]
    pub fn key(&self) -> &str {
        &self.key
    }

    /// A human-readable label in `platform`'s style: `⇧⌘K` or `Ctrl+Shift+K`.
    #[must_use]
    pub fn label(&self, platform: Platform) -> String {
        let key = key_label(&self.key);
        let m = self.modifiers;
        match platform {
            Platform::Mac => {
                let mut label = String::new();
                for (held, symbol) in [
                    (m.function, "fn "),
                    (m.control, "⌃"),
                    (m.alt, "⌥"),
                    (m.shift, "⇧"),
                    (m.platform, "⌘"),
                ] {
                    if held {
                        label.push_str(symbol);
                    }
                }
                label.push_str(&key);
                label
            }
            Platform::Other => {
                let mut parts: Vec<String> = [
                    (m.control, "Ctrl"),
                    (m.alt, "Alt"),
                    (m.shift, "Shift"),
                    (m.platform, "Super"),
                    (m.function, "Fn"),
                ]
                .into_iter()
                .filter(|(held, _)| *held)
                .map(|(_, name)| name.to_owned())
                .collect();
                parts.push(key);
                parts.join("+")
            }
        }
    }
}

/// The key `key` in GPUI's notation, or `None` when it is not a key.
fn normalize_key(key: &str) -> Option<String> {
    let lower = key.trim().to_lowercase();
    let alias = match lower.as_str() {
        "esc" => "escape",
        "return" => "enter",
        "del" => "delete",
        "ins" => "insert",
        "pgup" | "page_up" => "pageup",
        "pgdn" | "pgdown" | "page_down" => "pagedown",
        "arrowleft" => "left",
        "arrowright" => "right",
        "arrowup" => "up",
        "arrowdown" => "down",
        "spacebar" => "space",
        "plus" => "+",
        "minus" => "-",
        "equal" | "equals" => "=",
        "comma" => ",",
        "period" => ".",
        "slash" => "/",
        other => other,
    };
    let mut chars = alias.chars();
    let single = matches!((chars.next(), chars.next()), (Some(c), None) if !c.is_whitespace() && !c.is_control());
    let function = alias
        .strip_prefix('f')
        .and_then(|n| n.parse::<u8>().ok())
        .is_some_and(|n| (1..=24).contains(&n));
    (single || function || NAMED_KEYS.contains(&alias)).then(|| alias.to_owned())
}

/// The key as shown to people: `Space`, `→`, `K`.
fn key_label(key: &str) -> String {
    match key {
        "left" => "←".to_owned(),
        "right" => "→".to_owned(),
        "up" => "↑".to_owned(),
        "down" => "↓".to_owned(),
        "pageup" => "Page Up".to_owned(),
        "pagedown" => "Page Down".to_owned(),
        _ => {
            let mut chars = key.chars();
            chars
                .next()
                .map(|first| first.to_uppercase().chain(chars).collect())
                .unwrap_or_default()
        }
    }
}

impl FromStr for Keystroke {
    type Err = KeystrokeError;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let text = input.trim();
        if text.is_empty() {
            return Err(KeystrokeError::new(ParseErrorKind::Empty, input));
        }
        let mut modifiers = Modifiers::default();
        let mut rest = text;
        loop {
            // A separator at index 0 is the key itself (`-` or `+`), never a split point.
            let split = rest
                .char_indices()
                .skip(1)
                .find(|(_, c)| *c == '-' || *c == '+')
                .map(|(index, _)| index);
            let Some(index) = split else {
                break;
            };
            let token = rest[..index].trim().to_lowercase();
            match token.as_str() {
                "ctrl" | "control" | "ctl" => modifiers.control = true,
                "alt" | "option" | "opt" => modifiers.alt = true,
                "shift" => modifiers.shift = true,
                "cmd" | "command" | "super" | "win" | "meta" | "platform" => {
                    modifiers.platform = true;
                }
                "fn" | "function" => modifiers.function = true,
                _ => return Err(KeystrokeError::new(ParseErrorKind::UnknownModifier, input)),
            }
            rest = &rest[index + 1..];
            if rest.is_empty() {
                return Err(KeystrokeError::new(ParseErrorKind::MissingKey, input));
            }
        }
        Self::new(modifiers, rest).map_err(|error| KeystrokeError::new(error.kind, input))
    }
}

impl fmt::Display for Keystroke {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let m = self.modifiers;
        for (held, name) in [
            (m.control, "ctrl-"),
            (m.alt, "alt-"),
            (m.shift, "shift-"),
            (m.platform, "cmd-"),
            (m.function, "fn-"),
        ] {
            if held {
                f.write_str(name)?;
            }
        }
        f.write_str(&self.key)
    }
}

impl From<Keystroke> for String {
    fn from(stroke: Keystroke) -> Self {
        stroke.to_string()
    }
}

impl TryFrom<String> for Keystroke {
    type Error = KeystrokeError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        text.parse()
    }
}

/// Several actions bound to the same keystroke.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The shared keystroke.
    pub keystroke: Keystroke,
    /// The actions bound to it, in [`Action`] order.
    pub actions: Vec<Action>,
}

/// Each action's keystroke, starting from the platform defaults.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Keymap {
    platform: Platform,
    bindings: BTreeMap<Action, Keystroke>,
}

impl Keymap {
    /// The default shortcuts for `platform`.
    #[must_use]
    pub fn defaults(platform: Platform) -> Self {
        Self {
            platform,
            bindings: default_bindings(platform),
        }
    }

    /// The defaults for `platform` with the user's overrides applied.
    ///
    /// Overrides that cannot be understood are skipped and returned, so one
    /// bad entry never discards the others.
    #[must_use]
    pub fn from_settings(
        platform: Platform,
        settings: &ShortcutSettings,
    ) -> (Self, Vec<KeystrokeError>) {
        let mut keymap = Self::defaults(platform);
        let mut errors = Vec::new();
        for (id, text) in &settings.bindings {
            let Some(action) = Action::from_id(id) else {
                errors.push(KeystrokeError::new(ParseErrorKind::UnknownAction, id));
                continue;
            };
            if text.trim().is_empty() {
                keymap.bindings.remove(&action);
                continue;
            }
            match text.parse() {
                Ok(stroke) => {
                    keymap.bindings.insert(action, stroke);
                }
                Err(error) => errors.push(error),
            }
        }
        (keymap, errors)
    }

    /// The overrides that turn the defaults into this keymap, for
    /// [`ShortcutSettings::bindings`]. Unbound defaults map to `""`.
    #[must_use]
    pub fn overrides(&self) -> BTreeMap<String, String> {
        let defaults = default_bindings(self.platform);
        Action::all()
            .into_iter()
            .filter_map(|action| {
                let current = self.bindings.get(&action);
                (current != defaults.get(&action)).then(|| {
                    (
                        action.id(),
                        current.map(ToString::to_string).unwrap_or_default(),
                    )
                })
            })
            .collect()
    }

    /// The platform whose defaults this keymap starts from.
    #[must_use]
    pub fn platform(&self) -> Platform {
        self.platform
    }

    /// The keystroke bound to `action`.
    #[must_use]
    pub fn binding(&self, action: Action) -> Option<&Keystroke> {
        self.bindings.get(&action)
    }

    /// The first action, in [`Action`] order, bound to `keystroke`.
    #[must_use]
    pub fn action(&self, keystroke: &Keystroke) -> Option<Action> {
        self.bindings
            .iter()
            .find(|(_, bound)| *bound == keystroke)
            .map(|(action, _)| *action)
    }

    /// Every binding in [`Action`] order.
    pub fn iter(&self) -> impl Iterator<Item = (Action, &Keystroke)> {
        self.bindings
            .iter()
            .map(|(action, stroke)| (*action, stroke))
    }

    /// Binds `action` to `keystroke`, or unbinds it with `None`.
    ///
    /// Returns the other actions already bound to the same keystroke; they keep
    /// their binding so the caller can ask the user which one to keep.
    ///
    /// # Panics
    ///
    /// Panics when `action` is not [valid](Action::is_valid).
    pub fn set(&mut self, action: Action, keystroke: Option<Keystroke>) -> Vec<Action> {
        assert!(
            action.is_valid(),
            "shortcut action out of range: {action:?}"
        );
        match keystroke {
            Some(stroke) => {
                let clashes = self
                    .bindings
                    .iter()
                    .filter(|(other, bound)| **other != action && **bound == stroke)
                    .map(|(other, _)| *other)
                    .collect();
                self.bindings.insert(action, stroke);
                clashes
            }
            None => {
                self.bindings.remove(&action);
                Vec::new()
            }
        }
    }

    /// Restores the default binding of `action`.
    pub fn reset(&mut self, action: Action) {
        match default_bindings(self.platform).remove(&action) {
            Some(stroke) => {
                self.bindings.insert(action, stroke);
            }
            None => {
                self.bindings.remove(&action);
            }
        }
    }

    /// Keystrokes bound to more than one action.
    #[must_use]
    pub fn conflicts(&self) -> Vec<Conflict> {
        let mut by_stroke: BTreeMap<&Keystroke, Vec<Action>> = BTreeMap::new();
        for (action, stroke) in &self.bindings {
            by_stroke.entry(stroke).or_default().push(*action);
        }
        by_stroke
            .into_iter()
            .filter(|(_, actions)| actions.len() > 1)
            .map(|(keystroke, actions)| Conflict {
                keystroke: keystroke.clone(),
                actions,
            })
            .collect()
    }
}

/// The built-in shortcuts of `platform`.
fn default_bindings(platform: Platform) -> BTreeMap<Action, Keystroke> {
    // Command on macOS, Control elsewhere.
    let primary = match platform {
        Platform::Mac => "cmd",
        Platform::Other => "ctrl",
    };
    let (back, forward) = match platform {
        Platform::Mac => ("cmd-[", "cmd-]"),
        Platform::Other => ("alt-left", "alt-right"),
    };
    let mut table: Vec<(Action, String)> = vec![
        (Action::PlayPause, "space".to_owned()),
        (Action::Next, format!("{primary}-right")),
        (Action::Previous, format!("{primary}-left")),
        (Action::SeekForward, "shift-right".to_owned()),
        (Action::SeekBack, "shift-left".to_owned()),
        (Action::SeekForwardLong, format!("{primary}-shift-right")),
        (Action::SeekBackLong, format!("{primary}-shift-left")),
        (Action::VolumeUp, format!("{primary}-up")),
        (Action::VolumeDown, format!("{primary}-down")),
        (Action::Mute, format!("{primary}-shift-down")),
        (Action::Shuffle, format!("{primary}-s")),
        (Action::Repeat, format!("{primary}-r")),
        (Action::AbRepeat, format!("{primary}-shift-r")),
        (Action::Like, format!("{primary}-l")),
        (Action::Search, format!("{primary}-f")),
        (Action::Back, back.to_owned()),
        (Action::Forward, forward.to_owned()),
        (Action::ToggleQueue, format!("{primary}-shift-q")),
        (Action::ToggleLyrics, format!("{primary}-shift-l")),
        (Action::ToggleMiniPlayer, format!("{primary}-shift-m")),
        (Action::NowPlaying, format!("{primary}-shift-n")),
        (Action::SleepTimer, format!("{primary}-shift-t")),
        (Action::Quit, format!("{primary}-q")),
    ];
    table.extend((1..=5).map(|stars| (Action::Rate(stars), format!("{primary}-alt-{stars}"))));
    table.extend((1..=9).map(|page| (Action::FocusPage(page), format!("{primary}-{page}"))));
    table
        .into_iter()
        .map(|(action, text)| {
            let stroke = text
                .parse()
                .unwrap_or_else(|error| panic!("built-in shortcut {text} must parse: {error}"));
            (action, stroke)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(text: &str) -> Keystroke {
        text.parse().unwrap()
    }

    #[test]
    fn parse_and_format_canonically() {
        assert_eq!(stroke("Shift+Ctrl+K").to_string(), "ctrl-shift-k");
        assert_eq!(stroke("cmd-,").to_string(), "cmd-,");
        assert_eq!(stroke("ctrl--").to_string(), "ctrl--");
        assert_eq!(stroke("ctrl-+").to_string(), "ctrl-+");
        assert_eq!(stroke("-").to_string(), "-");
        assert_eq!(stroke("super-Esc").to_string(), "cmd-escape");
        assert_eq!(stroke("alt-F12").to_string(), "alt-f12");
        assert_eq!(stroke("Control+Return").to_string(), "ctrl-enter");
    }

    #[test]
    fn parse_rejects_bad_input() {
        assert!("".parse::<Keystroke>().is_err());
        assert!("hyper-k".parse::<Keystroke>().is_err());
        assert!("ctrl-".parse::<Keystroke>().is_err());
        assert!("ctrl-banana".parse::<Keystroke>().is_err());
        assert!("f25".parse::<Keystroke>().is_err());
    }

    #[test]
    fn labels_follow_platform_style() {
        assert_eq!(
            stroke("ctrl-shift-k").label(Platform::Other),
            "Ctrl+Shift+K"
        );
        assert_eq!(stroke("cmd-shift-k").label(Platform::Mac), "⇧⌘K");
        assert_eq!(stroke("space").label(Platform::Other), "Space");
        assert_eq!(stroke("alt-left").label(Platform::Other), "Alt+←");
    }

    #[test]
    fn action_ids_round_trip() {
        let all = Action::all();
        assert_eq!(all.len(), PLAIN_ACTIONS.len() + 5 + 9);
        for action in all {
            assert_eq!(Action::from_id(&action.id()), Some(action));
        }
        assert_eq!(Action::from_id("rate_6"), None);
        assert_eq!(Action::from_id("focus_page_0"), None);
        assert_eq!(Action::from_id("nope"), None);
    }

    #[test]
    fn defaults_cover_every_action_without_conflicts() {
        for platform in [Platform::Mac, Platform::Other] {
            let keymap = Keymap::defaults(platform);
            assert!(keymap.conflicts().is_empty(), "{:?}", keymap.conflicts());
            for action in Action::all() {
                assert!(keymap.binding(action).is_some(), "{action:?} unbound");
            }
            assert!(keymap.overrides().is_empty());
        }
        assert_eq!(
            Keymap::defaults(Platform::Mac).binding(Action::Quit),
            Some(&stroke("cmd-q"))
        );
        assert_eq!(
            Keymap::defaults(Platform::Other).binding(Action::Quit),
            Some(&stroke("ctrl-q"))
        );
    }

    #[test]
    fn set_reports_conflicts_and_overrides_round_trip() {
        let mut keymap = Keymap::defaults(Platform::Other);
        let clashes = keymap.set(Action::Like, Some(stroke("ctrl-f")));
        assert_eq!(clashes, vec![Action::Search]);
        assert_eq!(keymap.conflicts().len(), 1);
        keymap.set(Action::Mute, None);
        let overrides = keymap.overrides();
        assert_eq!(overrides.get("like").map(String::as_str), Some("ctrl-f"));
        assert_eq!(overrides.get("mute").map(String::as_str), Some(""));
        let settings = ShortcutSettings {
            bindings: overrides,
            ..ShortcutSettings::default()
        };
        let (restored, errors) = Keymap::from_settings(Platform::Other, &settings);
        assert!(errors.is_empty());
        assert_eq!(restored, keymap);
        keymap.reset(Action::Like);
        keymap.reset(Action::Mute);
        assert_eq!(keymap, Keymap::defaults(Platform::Other));
    }

    #[test]
    fn bad_overrides_are_skipped() {
        let mut settings = ShortcutSettings::default();
        settings
            .bindings
            .insert("teleport".to_owned(), "ctrl-t".to_owned());
        settings
            .bindings
            .insert("mute".to_owned(), "ctrl-nonsense".to_owned());
        settings
            .bindings
            .insert("like".to_owned(), "ctrl-k".to_owned());
        let (keymap, errors) = Keymap::from_settings(Platform::Other, &settings);
        assert_eq!(errors.len(), 2);
        assert!(errors.iter().any(KeystrokeError::is_unknown_action));
        assert_eq!(keymap.binding(Action::Like), Some(&stroke("ctrl-k")));
        assert_eq!(keymap.action(&stroke("ctrl-k")), Some(Action::Like));
    }

    #[test]
    fn serde_uses_strings() {
        let json = serde_json::to_string(&(Action::Rate(3), stroke("ctrl-shift-a"))).unwrap();
        assert_eq!(json, r#"["rate_3","ctrl-shift-a"]"#);
        let back: (Action, Keystroke) = serde_json::from_str(&json).unwrap();
        assert_eq!(back, (Action::Rate(3), stroke("ctrl-shift-a")));
    }
}
