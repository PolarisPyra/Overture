//! State of the services around the player, the events they raise for the window, and shortcuts.

// Rust guideline compliant 2026-10-09

use gpui::{Context, EventEmitter};
use overture_system::keymap::{Action, Keymap, Keystroke, Platform};

use super::{
    Store, accent::AccentState, cast::CastState, convert::ConvertState, desktop::DesktopState,
    lyrics::LyricsCache,
};

/// Something only the window can do, asked for by the store.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StoreEvent {
    /// Bring the main window to the front.
    Raise,
    /// Open the mini player, or close it when it is open.
    ToggleMiniPlayer,
}

impl EventEmitter<StoreEvent> for Store {}

/// Everything the child modules of the store keep, in one field of [`Store`].
#[derive(Debug, Default)]
pub(super) struct Shell {
    /// Media controls, single instance and the control API.
    pub desktop: DesktopState,
    /// Lyrics loaded so far.
    pub lyrics: LyricsCache,
    /// The accent taken from the playing cover.
    pub accent: AccentState,
    /// Play-on discovery and the active renderer.
    pub cast: CastState,
    /// The running or last finished conversion.
    pub convert: ConvertState,
    /// Output devices found by the last listing.
    pub devices: Vec<overture_audio::DeviceInfo>,
    /// Whether a device listing is running.
    pub listing_devices: bool,
    /// Cache sizes as last measured.
    pub caches: Vec<super::caches::CacheUsage>,
    /// The action whose shortcut is being recorded in settings.
    pub recording: Option<Action>,
}

impl Store {
    /// The keyboard shortcuts: this platform's defaults with the user's changes.
    ///
    /// Entries of the settings that cannot be understood are skipped.
    #[must_use]
    pub fn keymap(&self) -> Keymap {
        Keymap::from_settings(Platform::current(), &self.config.shortcuts).0
    }

    /// Binds `action` to `keystroke`, or unbinds it with `None`.
    ///
    /// Returns the other actions bound to the same keystroke; they keep it
    /// until the user changes them, and the first in [`Action`] order wins.
    pub fn set_shortcut(
        &mut self,
        action: Action,
        keystroke: Option<Keystroke>,
        cx: &mut Context<Self>,
    ) -> Vec<Action> {
        if !action.is_valid() {
            return Vec::new();
        }
        let mut keymap = self.keymap();
        let clashes = keymap.set(action, keystroke);
        self.save_keymap(&keymap, cx);
        clashes
    }

    /// Restores the default shortcut of `action`.
    pub fn reset_shortcut(&mut self, action: Action, cx: &mut Context<Self>) {
        let mut keymap = self.keymap();
        keymap.reset(action);
        self.save_keymap(&keymap, cx);
    }

    /// Restores every default shortcut.
    pub fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.config.shortcuts.bindings.clear();
        self.save_later(cx);
        cx.notify();
    }

    /// Stores `keymap` as overrides of the defaults.
    fn save_keymap(&mut self, keymap: &Keymap, cx: &mut Context<Self>) {
        self.config.shortcuts.bindings = keymap.overrides();
        self.save_later(cx);
        cx.notify();
    }
}
