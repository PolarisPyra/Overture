//! Keyboard shortcuts of the main window.

// Rust guideline compliant 2026-10-09

/// What a shortcut does.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Shortcut {
    /// Play or pause.
    PlayPause,
    /// Next track.
    Next,
    /// Previous track.
    Previous,
    /// Five seconds forward.
    SeekForward,
    /// Five seconds back.
    SeekBack,
    /// Volume up a step.
    VolumeUp,
    /// Volume down a step.
    VolumeDown,
    /// Focus the search field.
    Search,
    /// Go back in navigation history.
    Back,
}

/// A key combination in GPUI's notation and what it does.
#[derive(Debug, Clone, Copy)]
pub struct Binding {
    /// Keystroke such as `ctrl-f`.
    pub keys: &'static str,
    /// The action it triggers.
    pub shortcut: Shortcut,
}

/// The window's shortcuts, matching the Overture web interface.
pub const BINDINGS: &[Binding] = &[
    Binding {
        keys: "space",
        shortcut: Shortcut::PlayPause,
    },
    Binding {
        keys: "ctrl-right",
        shortcut: Shortcut::Next,
    },
    Binding {
        keys: "ctrl-left",
        shortcut: Shortcut::Previous,
    },
    Binding {
        keys: "shift-right",
        shortcut: Shortcut::SeekForward,
    },
    Binding {
        keys: "shift-left",
        shortcut: Shortcut::SeekBack,
    },
    Binding {
        keys: "ctrl-up",
        shortcut: Shortcut::VolumeUp,
    },
    Binding {
        keys: "ctrl-down",
        shortcut: Shortcut::VolumeDown,
    },
    Binding {
        keys: "ctrl-f",
        shortcut: Shortcut::Search,
    },
    Binding {
        keys: "alt-left",
        shortcut: Shortcut::Back,
    },
];
