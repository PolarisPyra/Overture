//! Plays generated tracks through the real output device, muted, and checks
//! the engine's transitions and events.
//!
//! Ignored by default because it needs an audio device and `ffmpeg`; run it
//! with `cargo test -p overture-audio --test engine -- --ignored`.

// Rust guideline compliant 2026-10-09

use std::{
    path::PathBuf,
    process::{Command, Stdio},
    sync::mpsc,
    time::{Duration, Instant},
};

use overture_audio::{Engine, EngineEvent, Event, Transition};

/// Encodes `seconds` of a quiet sine at `hz` as FLAC into `dir`.
fn tone(dir: &std::path::Path, name: &str, hz: u32, seconds: f64) -> PathBuf {
    let path = dir.join(name);
    let source = format!("sine=frequency={hz}:sample_rate=44100:duration={seconds}");
    let status = Command::new("ffmpeg")
        .args([
            "-nostdin", "-v", "error", "-y", "-f", "lavfi", "-i", &source, "-ac", "2",
        ])
        .arg(&path)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .expect("ffmpeg runs");
    assert!(status.success());
    path
}

/// Waits for the next track event, up to `limit`.
fn next_event(engine: &Engine, wake: &mpsc::Receiver<()>, limit: Duration) -> Option<Event> {
    let deadline = Instant::now() + limit;
    loop {
        if let Some(event) = engine.take_events().into_iter().next() {
            return Some(event);
        }
        let left = deadline.checked_duration_since(Instant::now())?;
        let _ = wake.recv_timeout(left.min(Duration::from_millis(50)));
    }
}

#[test]
#[ignore = "needs an audio output device and ffmpeg"]
fn crossfade_advances_then_ends() {
    let dir = std::env::temp_dir().join(format!("overture-engine-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the temp dir is writable");
    let first = tone(&dir, "a.flac", 440, 3.0);
    let second = tone(&dir, "b.flac", 660, 2.0);
    let (sender, wake) = mpsc::channel();
    let engine = Engine::new(move || {
        let _ = sender.send(());
    });
    engine.set_volume(0.0);
    engine.set_transition(Transition::Crossfade(Duration::from_secs(1)));
    engine.load(1, first, Duration::ZERO, 0.0);
    engine.queue_next(Some((2, second, 0.0)));
    engine.set_paused(false);
    let started = Instant::now();
    let advanced = next_event(&engine, &wake, Duration::from_secs(10));
    assert!(matches!(advanced, Some(Event::Advanced(2))), "{advanced:?}");
    let at = started.elapsed().as_secs_f64();
    // The fade begins one second before the 3 s track ends.
    assert!((1.6..2.6).contains(&at), "advanced after {at} s");
    let status = engine.status();
    assert_eq!(status.token, Some(2));
    assert!(status.output.is_some());
    let ended = next_event(&engine, &wake, Duration::from_secs(10));
    assert!(matches!(ended, Some(Event::Ended(2))), "{ended:?}");
    let total = started.elapsed().as_secs_f64();
    // 3 s + 2 s with one second of overlap.
    assert!((3.6..4.8).contains(&total), "ended after {total} s");
    assert!(
        engine
            .take_engine_events()
            .iter()
            .any(|event| matches!(event, EngineEvent::OutputChanged { .. }))
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs an audio output device and ffmpeg"]
fn gapless_seek_and_range_end() {
    let dir = std::env::temp_dir().join(format!("overture-gapless-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the temp dir is writable");
    let first = tone(&dir, "a.flac", 440, 6.0);
    let (sender, wake) = mpsc::channel();
    let engine = Engine::new(move || {
        let _ = sender.send(());
    });
    engine.set_volume(0.0);
    engine.play(overture_audio::TrackRequest {
        start: Duration::from_secs(1),
        end: Some(Duration::from_secs(5)),
        ..overture_audio::TrackRequest::new(7, first)
    });
    engine.set_paused(false);
    std::thread::sleep(Duration::from_millis(500));
    let position = engine.status().position.as_secs_f64();
    assert!((0.2..0.8).contains(&position), "position {position}");
    engine.seek_track(overture_audio::TrackRequest {
        start: Duration::from_secs(1),
        end: Some(Duration::from_secs(5)),
        position: Duration::from_secs(3),
        ..overture_audio::TrackRequest::new(7, dir.join("a.flac"))
    });
    let started = Instant::now();
    let ended = next_event(&engine, &wake, Duration::from_secs(5));
    assert!(matches!(ended, Some(Event::Ended(7))), "{ended:?}");
    // One second of the four-second range was left after the seek.
    let left = started.elapsed().as_secs_f64();
    assert!((0.7..1.6).contains(&left), "ended after {left} s");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
#[ignore = "needs an audio output device and ffmpeg"]
fn devices_are_listed_and_hot_switching_keeps_the_position() {
    let devices = overture_audio::output_devices();
    assert!(!devices.is_empty());
    assert!(
        devices
            .iter()
            .all(|device| !device.id.is_empty() && !device.host.is_empty())
    );
    let dir = std::env::temp_dir().join(format!("overture-switch-{}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("the temp dir is writable");
    let track = tone(&dir, "a.flac", 440, 6.0);
    let engine = Engine::new(|| {});
    engine.set_volume(0.0);
    engine.load(3, track, Duration::ZERO, 0.0);
    engine.set_paused(false);
    std::thread::sleep(Duration::from_millis(1_500));
    let chosen = devices
        .iter()
        .find(|device| device.is_default)
        .unwrap_or(&devices[0]);
    engine.set_output(overture_audio::OutputConfig {
        device: Some(chosen.id.clone()),
        settings: overture_audio::DeviceSettings::default(),
    });
    std::thread::sleep(Duration::from_millis(700));
    let status = engine.status();
    assert_eq!(status.token, Some(3));
    let position = status.position.as_secs_f64();
    assert!((1.6..2.6).contains(&position), "position {position}");
    let _ = std::fs::remove_dir_all(&dir);
}
