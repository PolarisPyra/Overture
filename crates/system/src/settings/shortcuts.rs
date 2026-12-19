//! User changes to keyboard shortcuts (see [`crate::keymap`]).

// Rust guideline compliant 2026-10-09

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Keyboard shortcut overrides.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShortcutSettings {
    /// Action identifier (such as `"play_pause"`) to keystroke (such as
    /// `"ctrl-shift-p"`); an empty keystroke unbinds the action. Actions not
    /// listed keep their defaults. Kept as strings so an entry this version
    /// does not know never prevents the rest from loading.
    pub bindings: BTreeMap<String, String>,
    /// Whether hardware media keys work while Overture is in the background.
    pub global_media_keys: bool,
}

impl Default for ShortcutSettings {
    fn default() -> Self {
        Self {
            bindings: BTreeMap::new(),
            global_media_keys: true,
        }
    }
}
