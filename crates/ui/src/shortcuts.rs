//! Keyboard shortcuts: matching key presses against the user's keymap and carrying out actions.
//!
//! Shortcuts are matched in a key-down handler on the window's root rather
//! than registered as GPUI key bindings, so a changed binding applies on the
//! next key press without rebuilding a key context tree.

// Rust guideline compliant 2026-10-09

use std::time::Duration;

use gpui::{App, Entity};
use overture_system::keymap::{Action, Keystroke, Modifiers};

use crate::{
    nav::{Panel, Route, Router},
    store::Store,
    tokens::VOLUME_STEP,
};

/// The pages `FocusPage(1)` to `FocusPage(9)` open, in library order.
pub const PAGES: [Route; 9] = [
    Route::Home,
    Route::Albums,
    Route::Artists,
    Route::Songs,
    Route::Playlists,
    Route::Favorites,
    Route::NowPlaying,
    Route::Settings,
    Route::Stats,
];

/// Sleep timer lengths the shortcut steps through, ending with off.
pub const SLEEP_STEPS: [Option<Duration>; 6] = [
    Some(Duration::from_secs(15 * 60)),
    Some(Duration::from_secs(30 * 60)),
    Some(Duration::from_secs(45 * 60)),
    Some(Duration::from_secs(60 * 60)),
    Some(Duration::from_secs(90 * 60)),
    None,
];

/// The keymap's notation of the GPUI key press `event`, or `None` for a lone modifier.
#[must_use]
pub fn keystroke(event: &gpui::Keystroke) -> Option<Keystroke> {
    let modifiers = Modifiers {
        control: event.modifiers.control,
        alt: event.modifiers.alt,
        shift: event.modifiers.shift,
        platform: event.modifiers.platform,
        function: event.modifiers.function,
    };
    Keystroke::new(modifiers, &event.key).ok()
}

/// Whether `stroke` would type text, so it must reach a focused text field instead.
#[must_use]
pub fn types_text(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers();
    let chord = modifiers.control || modifiers.alt || modifiers.platform;
    let key = stroke.key();
    // Single characters, space and the editing keys belong to the field.
    !chord
        && (key.chars().count() == 1
            || matches!(
                key,
                "space" | "backspace" | "delete" | "left" | "right" | "home" | "end" | "enter"
            ))
}

/// Whether `stroke` edits or moves through text in a focused text field.
///
/// Wider than [`types_text`]: arrows, word jumps and clipboard chords belong
/// to the field too, so while one is focused they never run shortcuts.
#[must_use]
pub fn edits_text(stroke: &Keystroke) -> bool {
    let modifiers = stroke.modifiers();
    let chord = modifiers.control || modifiers.platform;
    let key = stroke.key();
    types_text(stroke)
        || matches!(
            key,
            "left" | "right" | "up" | "down" | "home" | "end" | "backspace" | "delete"
        )
        || (chord && matches!(key, "a" | "c" | "v" | "x" | "z" | "y"))
}

/// Every new press runs immediately. Only continuous controls accept key repeats.
///
/// Seeking and volume steps repeat; toggles such as play/pause fire once per press.
#[must_use]
pub fn should_run(action: Action, held: bool) -> bool {
    !held || action.seek_secs().is_some() || matches!(action, Action::VolumeUp | Action::VolumeDown)
}

/// The sleep timer after `current` in [`SLEEP_STEPS`]: the next longer one, then off.
#[must_use]
pub fn next_sleep_step(current: Option<Duration>) -> Option<Duration> {
    let Some(left) = current else {
        return SLEEP_STEPS[0];
    };
    SLEEP_STEPS
        .iter()
        .copied()
        .find(|step| step.is_none_or(|step| step > left))
        .flatten()
}

/// Carries out `action`, except [`Action::Search`], which needs the search field.
pub fn perform(action: Action, store: &Entity<Store>, router: &Entity<Router>, cx: &mut App) {
    let seek = action.seek_secs();
    match action {
        Action::PlayPause => store.update(cx, |store, cx| store.toggle(cx)),
        Action::Next => store.update(cx, |store, cx| store.next(cx)),
        Action::Previous => store.update(cx, |store, cx| store.previous(cx)),
        Action::SeekForward | Action::SeekBack | Action::SeekForwardLong | Action::SeekBackLong => {
            let secs = seek.unwrap_or_default();
            let step = Duration::from_secs(u64::from(secs.unsigned_abs()));
            store.update(cx, |store, cx| store.seek_by(step, secs > 0, cx));
        }
        Action::VolumeUp | Action::VolumeDown => store.update(cx, |store, cx| {
            let step = if action == Action::VolumeUp {
                VOLUME_STEP
            } else {
                -VOLUME_STEP
            };
            let volume = store.player.volume;
            store.set_volume(volume + step, cx);
        }),
        Action::Mute => store.update(cx, |store, cx| store.toggle_mute(cx)),
        Action::Shuffle => store.update(cx, |store, cx| store.toggle_shuffle(cx)),
        Action::Repeat => store.update(cx, |store, cx| store.cycle_repeat(cx)),
        Action::AbRepeat => store.update(cx, |store, cx| store.cycle_ab_loop(cx)),
        Action::Like => store.update(cx, |store, cx| {
            if let Some(id) = store.player.track {
                store.toggle_favorite(id, cx);
            }
        }),
        Action::Rate(stars) => store.update(cx, |store, cx| {
            if let Some(id) = store.player.track {
                // Ratings are stored in half stars.
                store.set_rating(id, Some(stars.min(5) * 2), cx);
            }
        }),
        Action::Back => router.update(cx, |router, cx| router.back(cx)),
        Action::Forward => router.update(cx, |router, cx| router.forward(cx)),
        Action::ToggleQueue => {
            router.update(cx, |router, cx| router.toggle_panel(Panel::Queue, cx))
        }
        Action::ToggleLyrics => {
            router.update(cx, |router, cx| router.toggle_panel(Panel::Lyrics, cx));
        }
        Action::ToggleMiniPlayer => store.update(cx, |store, cx| store.toggle_mini_player(cx)),
        Action::NowPlaying => router.update(cx, |router, cx| {
            if router.route == Route::NowPlaying {
                router.back(cx);
            } else {
                router.go(Route::NowPlaying, cx);
            }
        }),
        Action::SleepTimer => store.update(cx, |store, cx| {
            let next = next_sleep_step(store.sleep_remaining());
            store.set_sleep_timer(next, cx);
        }),
        Action::FocusPage(page) => {
            if let Some(&route) = PAGES.get(usize::from(page).wrapping_sub(1)) {
                router.update(cx, |router, cx| router.go(route, cx));
            }
        }
        Action::Quit => cx.quit(),
        // The caller focuses its search field.
        Action::Search => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stroke(text: &str) -> Keystroke {
        text.parse().unwrap()
    }

    #[test]
    fn plain_keys_type_and_chords_do_not() {
        assert!(types_text(&stroke("k")));
        assert!(types_text(&stroke("shift-k")));
        assert!(types_text(&stroke("space")));
        assert!(!types_text(&stroke("ctrl-k")));
        assert!(!types_text(&stroke("alt-left")));
        assert!(!types_text(&stroke("f5")));
        assert!(!types_text(&stroke("pageup")));
    }

    #[test]
    fn gpui_keys_convert() {
        let event = gpui::Keystroke::parse("ctrl-shift-right").unwrap();
        assert_eq!(keystroke(&event), Some(stroke("ctrl-shift-right")));
    }

    #[test]
    fn sleep_steps_cycle_up_then_off() {
        assert_eq!(next_sleep_step(None), SLEEP_STEPS[0]);
        let ten = Some(Duration::from_secs(10 * 60));
        assert_eq!(next_sleep_step(ten), SLEEP_STEPS[0]);
        let almost_half_hour = Some(Duration::from_secs(29 * 60));
        assert_eq!(next_sleep_step(almost_half_hour), SLEEP_STEPS[1]);
        assert_eq!(next_sleep_step(Some(Duration::from_secs(90 * 60))), None);
    }

    #[test]
    fn space_toggles_once_and_seeking_repeats() {
        for held in [false, false, true, false] {
            assert_eq!(should_run(Action::PlayPause, held), !held);
        }
        assert!(should_run(Action::SeekForward, true));
        assert!(should_run(Action::VolumeDown, true));
    }

    #[test]
    fn text_fields_keep_editing_keys() {
        let stroke = |text: &str| text.parse::<Keystroke>().expect("valid keystroke");
        assert!(edits_text(&stroke("space")));
        assert!(edits_text(&stroke("ctrl-left")));
        assert!(edits_text(&stroke("ctrl-a")));
        assert!(!edits_text(&stroke("ctrl-shift-q")));
    }

    #[test]
    fn every_page_is_distinct() {
        for (i, a) in PAGES.iter().enumerate() {
            assert!(PAGES[i + 1..].iter().all(|b| a != b));
        }
    }
}
