//! The Updates pane: this build's version and the in-app updater.

// Rust guideline compliant 2026-10-09

use gpui::{AnyElement, App};
use overture_system::updates::{self, RELEASES_URL, VERSION};

use super::Kit;
use crate::updater::{self, UpdateState};

/// The Updates pane.
pub(crate) fn updates(kit: &Kit<'_>, cx: &mut App) -> AnyElement {
    let state = updater::state(cx);
    let version = if updates::is_development() {
        "Development build".to_owned()
    } else {
        format!("Overture {VERSION}")
    };
    let status = match &state {
        UpdateState::Idle if updates::is_development() => {
            "Builds from source check for updates only when you ask.".to_owned()
        }
        UpdateState::Idle => {
            "Overture checks for updates at launch and every six hours.".to_owned()
        }
        UpdateState::Checking => "Checking for updates…".to_owned(),
        UpdateState::UpToDate => "Overture is up to date.".to_owned(),
        UpdateState::Downloading { version, .. } => format!("Downloading Overture {version}…"),
        UpdateState::Ready { version } => {
            format!("Overture {version} is installed. Restart to start using it.")
        }
        UpdateState::Failed { message } => message.to_string(),
    };
    let ready = matches!(state, UpdateState::Ready { .. });
    let (label, enabled) = match &state {
        UpdateState::Checking => ("Checking…".to_owned(), false),
        UpdateState::Downloading { percent, .. } => (format!("Downloading {percent}%"), false),
        UpdateState::Ready { .. } => ("Restart to update".to_owned(), true),
        UpdateState::Idle | UpdateState::UpToDate | UpdateState::Failed { .. } => {
            ("Check for updates".to_owned(), true)
        }
    };
    let action = kit.button("update-action", label, None, enabled, move |_, cx| {
        if ready {
            updater::restart(cx);
        } else {
            updater::check(cx);
        }
    });
    let notes = kit.button("release-notes", "Open", None, true, |_, cx| {
        cx.open_url(RELEASES_URL);
    });
    kit.pane(
        "Updates",
        vec![
            kit.row(version, Some(&status), action),
            kit.row(
                "Release notes",
                Some("Every version and what changed in it"),
                notes,
            ),
        ],
    )
}
