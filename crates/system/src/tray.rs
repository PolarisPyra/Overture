//! The system tray icon, on Linux, Windows and macOS.
//!
//! [`Tray::start`] puts an Overture icon in the desktop's tray (the
//! notification area on Windows, the menu bar on macOS). A left click raises
//! the main window; the context menu (a right click) offers "Show Overture"
//! and "Quit". Both arrive as [`MediaRequest`]s on the same channel as the
//! MPRIS requests, so the app handles them in one place.
//!
//! On Linux and the BSDs the icon is a StatusNotifierItem served over D-Bus.
//! Desktops without a tray host there (plain GNOME without the AppIndicator
//! extension, for example) show no icon; the app runs as usual.

// Rust guideline compliant 2026-10-09

use tray_icon::{
    Icon, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
    menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem},
};

use crate::MediaRequest;

/// A 64 px copy of the app icon; tray hosts scale it to their size.
const ICON_PNG: &[u8] = include_bytes!("../../../assets/linux/overture-tray.png");
/// Menu id of the entry that raises the main window.
const SHOW_ID: &str = "overture-show";
/// Menu id of the entry that quits.
const QUIT_ID: &str = "overture-quit";

/// The tray icon; dropping it removes the icon.
pub(crate) struct Tray {
    /// On Linux and the BSDs the icon lives on its own thread, which drops it
    /// once this sender is gone.
    #[cfg(not(any(target_os = "windows", target_os = "macos")))]
    _stop: async_channel::Sender<()>,
    /// On Windows and macOS the icon belongs to the main thread's event loop.
    #[cfg(any(target_os = "windows", target_os = "macos"))]
    _icon: Option<TrayIcon>,
}

impl std::fmt::Debug for Tray {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tray").finish_non_exhaustive()
    }
}

impl Tray {
    /// Shows the tray icon; its clicks and menu entries are sent to `requests`.
    ///
    /// Call it on the main thread once the event loop runs: Windows and macOS
    /// need both. On Linux registration talks to D-Bus, so it moves to a
    /// thread of its own and never delays startup. Failures leave the app
    /// without an icon.
    pub(crate) fn start(requests: async_channel::Sender<MediaRequest>) -> Self {
        forward_events(requests);
        #[cfg(not(any(target_os = "windows", target_os = "macos")))]
        {
            let (stop, stopped) = async_channel::bounded::<()>(1);
            let _ = std::thread::Builder::new()
                .name("overture-tray".into())
                .spawn(move || {
                    let _icon = build();
                    // Ends with an error once the app drops the sender.
                    let _ = stopped.recv_blocking();
                });
            Self { _stop: stop }
        }
        #[cfg(any(target_os = "windows", target_os = "macos"))]
        {
            Self { _icon: build() }
        }
    }
}

/// Routes tray clicks and menu choices to `requests`.
///
/// Both handlers are process-wide, so a later call replaces them.
fn forward_events(requests: async_channel::Sender<MediaRequest>) {
    let clicks = requests.clone();
    TrayIconEvent::set_event_handler(Some(move |event: TrayIconEvent| {
        if let TrayIconEvent::Click {
            button: MouseButton::Left,
            button_state: MouseButtonState::Up,
            ..
        } = event
        {
            let _ = clicks.try_send(MediaRequest::Raise);
        }
    }));
    let _ = MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |event: MenuEvent| {
        let request = if event.id == SHOW_ID {
            MediaRequest::Raise
        } else if event.id == QUIT_ID {
            MediaRequest::Quit
        } else {
            return;
        };
        let _ = requests.try_send(request);
    })));
}

/// Creates the icon and its menu, or `None` when the platform refuses.
fn build() -> Option<TrayIcon> {
    let show = MenuItem::with_id(SHOW_ID, "Show Overture", true, None);
    let separator = PredefinedMenuItem::separator();
    let quit = MenuItem::with_id(QUIT_ID, "Quit", true, None);
    let menu = Menu::with_items(&[&show, &separator, &quit]).ok()?;
    let mut builder = TrayIconBuilder::new()
        .with_id("overture")
        .with_menu(Box::new(menu))
        .with_tooltip("Overture")
        .with_title("Overture")
        // A left click raises the window; the menu stays on the right button.
        .with_menu_on_left_click(false)
        .with_menu_on_right_click(true);
    if let Some(icon) = icon() {
        builder = builder.with_icon(icon);
    }
    builder.build().ok()
}

/// Decodes [`ICON_PNG`] into the icon the tray shows.
fn icon() -> Option<Icon> {
    let image = image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png).ok()?;
    let image = image.into_rgba8();
    let (width, height) = image.dimensions();
    Icon::from_rgba(image.into_raw(), width, height).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_icon_decodes() {
        let image = image::load_from_memory_with_format(ICON_PNG, image::ImageFormat::Png)
            .expect("the embedded tray icon is a valid PNG");
        assert_eq!((image.width(), image.height()), (64, 64));
        assert!(icon().is_some());
    }
}
