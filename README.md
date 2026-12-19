# Overture

Overture is a Rust desktop music player built with GPUI. It scans a local music folder, reads audio tags and album art, and plays tracks through the system audio device.

## Run

```sh
cargo run -p overture-desktop
```

The first scan uses the operating system's default music folder when one is available. Settings and the library database live in the platform's standard config and data directories under `overture`.

## Current interface

The window includes album coverflow and album pages, plus artist and track listings. It also has favorites, playlists, track search, playback controls, a queue panel and appearance settings. A system tray icon (Linux, Windows and macOS) raises the window on a left click and offers Show and Quit on a right click. Track and album context menus can enqueue music or add tracks to an existing playlist. The current settings page can rescan the configured music folder.

The workspace is split into `audio`, `library`, `playback`, `system`, `ui`, and `desktop` crates. The audio crate handles decoding and output, the library crate scans and indexes files, and the UI crate contains the GPUI views and shared state.
