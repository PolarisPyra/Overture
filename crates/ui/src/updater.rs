//! The in-app updater's state, shared by Settings and the toast that offers a restart.
//!
//! A release build checks [`FIRST_CHECK`] after launch and every
//! [`CHECK_EVERY`] after that. When a newer release exists it downloads and
//! installs it right away, then offers a restart; the update takes effect at
//! the next start either way. A development build only checks when asked.

// Rust guideline compliant 2026-10-09

use std::{path::PathBuf, rc::Rc, time::Duration};

use gpui::{App, AsyncApp, Global, SharedString};
use overture_system::updates::{self, Release};

/// Wait after launch before the first check, so startup stays quick.
const FIRST_CHECK: Duration = Duration::from_secs(10);
/// Time between background checks, six hours.
const CHECK_EVERY: Duration = Duration::from_secs(6 * 60 * 60);

/// Where updating stands.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum UpdateState {
    /// No check has run yet.
    #[default]
    Idle,
    /// Asking GitHub for the latest release.
    Checking,
    /// This build is the latest release.
    UpToDate,
    /// Downloading `version`; `percent` of it has arrived.
    Downloading {
        /// The version on its way.
        version: String,
        /// How much has arrived, 0 to 100.
        percent: u8,
    },
    /// `version` is installed and runs from the next start.
    Ready {
        /// The installed version.
        version: String,
    },
    /// The last check or download failed.
    Failed {
        /// What went wrong, for the user.
        message: SharedString,
    },
}

/// The app-wide updater.
#[derive(Debug, Default)]
struct Updater {
    state: UpdateState,
    /// The executable to start on restart, captured before it was replaced.
    restart_path: Option<PathBuf>,
}

impl Global for Updater {}

/// Starts the background checks of a release build.
pub fn start(cx: &mut App) {
    cx.set_global(Updater::default());
    if updates::is_development() {
        return;
    }
    cx.spawn(async move |cx: &mut AsyncApp| {
        cx.background_executor().timer(FIRST_CHECK).await;
        loop {
            run(cx).await;
            cx.background_executor().timer(CHECK_EVERY).await;
        }
    })
    .detach();
}

/// Where updating stands now.
#[must_use]
pub fn state(cx: &App) -> UpdateState {
    cx.try_global::<Updater>()
        .map(|updater| updater.state.clone())
        .unwrap_or_default()
}

/// Checks for an update now, and installs one if found.
pub fn check(cx: &mut App) {
    cx.spawn(async move |cx: &mut AsyncApp| run(cx).await)
        .detach();
}

/// Quits and starts the installed update.
pub fn restart(cx: &mut App) {
    if let Some(path) = cx.default_global::<Updater>().restart_path.clone() {
        cx.set_restart_path(path);
    }
    cx.restart();
}

/// One check, then the install of what it finds.
async fn run(cx: &mut AsyncApp) {
    let busy = cx.update(|cx| {
        let updater = cx.default_global::<Updater>();
        let busy = matches!(
            updater.state,
            UpdateState::Checking | UpdateState::Downloading { .. } | UpdateState::Ready { .. }
        );
        if !busy {
            set(UpdateState::Checking, cx);
        }
        busy
    });
    if busy {
        return;
    }
    let found = cx
        .background_executor()
        .spawn(async { updates::check() })
        .await;
    match found {
        Ok(None) => cx.update(|cx| set(UpdateState::UpToDate, cx)),
        Ok(Some(release)) => install(release, cx).await,
        Err(error) => cx.update(|cx| fail(&error, cx)),
    }
}

/// Downloads and installs `release`, reporting progress, then offers a restart.
async fn install(release: Release, cx: &mut AsyncApp) {
    let version = release.version.clone();
    cx.update(|cx| {
        set(
            UpdateState::Downloading {
                version: version.clone(),
                percent: 0,
            },
            cx,
        );
    });
    let (report, reports) = async_channel::unbounded::<u8>();
    let installing = cx.background_executor().spawn(async move {
        let mut last = 0;
        updates::install(&release, |received, total| {
            let percent = u8::try_from(received.saturating_mul(100) / total.max(1)).unwrap_or(100);
            if percent != last {
                last = percent;
                let _ = report.try_send(percent.min(100));
            }
        })
    });
    while let Ok(percent) = reports.recv().await {
        let version = version.clone();
        cx.update(|cx| set(UpdateState::Downloading { version, percent }, cx));
    }
    let installed = installing.await;
    cx.update(|cx| match installed {
        Ok(path) => {
            cx.default_global::<Updater>().restart_path = Some(path);
            set(
                UpdateState::Ready {
                    version: version.clone(),
                },
                cx,
            );
            crate::components::toast::show_action(
                format!("Overture {version} is ready"),
                "Restart",
                Rc::new(restart),
                cx,
            );
        }
        Err(error) => fail(&error, cx),
    });
}

/// Records a failure and logs it.
fn fail(error: &updates::UpdateError, cx: &mut App) {
    log::warn!("update failed: {error}");
    set(
        UpdateState::Failed {
            message: error.to_string().into(),
        },
        cx,
    );
}

/// Stores `state` and redraws so Settings shows it.
fn set(state: UpdateState, cx: &mut App) {
    cx.default_global::<Updater>().state = state;
    cx.refresh_windows();
}
