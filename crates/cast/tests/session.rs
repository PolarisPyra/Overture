//! Session event derivation from status snapshots, and the polling thread.

// Rust guideline compliant 2026-10-09

use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;

use overture_cast::session::{MAX_CONSECUTIVE_ERRORS, Tracker};
use overture_cast::{
    Capabilities, CastMedia, CastStatus, PlaybackState, Renderer, RendererKind, RendererSession,
    Result, SessionEvent,
};

fn status(state: PlaybackState, secs: u64, url: &str) -> CastStatus {
    CastStatus {
        state,
        position: Duration::from_secs(secs),
        duration: Some(Duration::from_secs(200)),
        volume: Some(0.5),
        muted: Some(false),
        current_url: Some(url.to_owned()),
    }
}

fn non_position(events: Vec<SessionEvent>) -> Vec<SessionEvent> {
    events
        .into_iter()
        .filter(|e| !matches!(e, SessionEvent::Position { .. }))
        .collect()
}

#[test]
fn first_status_reports_state_position_and_volume() {
    let mut tracker = Tracker::new();
    tracker.loaded("http://h/1");
    let events = tracker.observe(&status(PlaybackState::Playing, 1, "http://h/1"));
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged(PlaybackState::Playing),
            SessionEvent::Position {
                position: Duration::from_secs(1),
                duration: Some(Duration::from_secs(200))
            },
            SessionEvent::Volume {
                volume: Some(0.5),
                muted: Some(false)
            },
        ]
    );
    // Unchanged state and volume only produce a position update.
    let events = tracker.observe(&status(PlaybackState::Playing, 2, "http://h/1"));
    assert_eq!(non_position(events), vec![]);
}

#[test]
fn natural_stop_is_an_end_but_user_stop_is_not() {
    let mut tracker = Tracker::new();
    tracker.loaded("http://h/1");
    tracker.observe(&status(PlaybackState::Playing, 199, "http://h/1"));
    let events = non_position(tracker.observe(&status(PlaybackState::Stopped, 0, "http://h/1")));
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged(PlaybackState::Stopped),
            SessionEvent::Ended
        ]
    );

    let mut tracker = Tracker::new();
    tracker.loaded("http://h/1");
    tracker.observe(&status(PlaybackState::Playing, 50, "http://h/1"));
    tracker.stopped_by_user();
    let events = non_position(tracker.observe(&status(PlaybackState::Stopped, 0, "http://h/1")));
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged(PlaybackState::Stopped)]
    );
}

#[test]
fn finished_state_is_an_end_once() {
    let mut tracker = Tracker::new();
    tracker.loaded("http://h/1");
    tracker.observe(&status(PlaybackState::Playing, 10, "http://h/1"));
    let events = non_position(tracker.observe(&status(PlaybackState::Finished, 0, "http://h/1")));
    assert_eq!(
        events,
        vec![
            SessionEvent::StateChanged(PlaybackState::Finished),
            SessionEvent::Ended
        ]
    );
    assert_eq!(
        non_position(tracker.observe(&status(PlaybackState::Finished, 0, "http://h/1"))),
        vec![]
    );
}

#[test]
fn paused_to_stopped_is_not_an_end() {
    let mut tracker = Tracker::new();
    tracker.observe(&status(PlaybackState::Paused, 10, "http://h/1"));
    let events = non_position(tracker.observe(&status(PlaybackState::Stopped, 0, "http://h/1")));
    assert_eq!(
        events,
        vec![SessionEvent::StateChanged(PlaybackState::Stopped)]
    );
}

#[test]
fn gapless_advance_is_reported() {
    let mut tracker = Tracker::new();
    tracker.loaded("http://h/1");
    tracker.queued_next(Some("http://h/2"));
    tracker.observe(&status(PlaybackState::Playing, 199, "http://h/1"));
    let events = non_position(tracker.observe(&status(PlaybackState::Playing, 0, "http://h/2")));
    assert_eq!(
        events,
        vec![SessionEvent::Advanced {
            url: "http://h/2".to_owned()
        }]
    );
    // Reported once only.
    assert_eq!(
        non_position(tracker.observe(&status(PlaybackState::Playing, 1, "http://h/2"))),
        vec![]
    );
}

#[test]
fn errors_are_reported_once_then_disconnect() {
    let mut tracker = Tracker::new();
    assert_eq!(
        tracker.failed("boom"),
        vec![SessionEvent::Error("boom".to_owned())]
    );
    for _ in 2..MAX_CONSECUTIVE_ERRORS {
        assert_eq!(tracker.failed("boom"), vec![]);
    }
    assert_eq!(tracker.failed("boom"), vec![SessionEvent::Disconnected]);
    assert!(tracker.is_disconnected());

    // A success resets the streak.
    let mut tracker = Tracker::new();
    tracker.failed("a");
    tracker.observe(&status(PlaybackState::Playing, 1, "x"));
    assert_eq!(
        tracker.failed("b"),
        vec![SessionEvent::Error("b".to_owned())]
    );
}

/// A renderer whose status is scripted by the test.
#[derive(Debug, Default)]
struct ScriptedRenderer {
    status: Mutex<CastStatus>,
    calls: Mutex<Vec<String>>,
}

impl ScriptedRenderer {
    fn record(&self, call: &str) -> Result<()> {
        self.calls.lock().expect("calls").push(call.to_owned());
        Ok(())
    }
}

impl Renderer for ScriptedRenderer {
    fn kind(&self) -> RendererKind {
        RendererKind::Upnp
    }
    fn id(&self) -> &str {
        "scripted"
    }
    fn name(&self) -> &str {
        "Scripted"
    }
    fn capabilities(&self) -> Capabilities {
        Capabilities::default()
    }
    fn load(&self, media: &CastMedia, _start: Duration, _autoplay: bool) -> Result<()> {
        let mut status = self.status.lock().expect("status");
        status.state = PlaybackState::Playing;
        status.current_url = Some(media.url.clone());
        drop(status);
        self.record("load")
    }
    fn set_next(&self, _media: Option<&CastMedia>) -> Result<()> {
        self.record("set_next")
    }
    fn play(&self) -> Result<()> {
        self.record("play")
    }
    fn pause(&self) -> Result<()> {
        self.record("pause")
    }
    fn stop(&self) -> Result<()> {
        self.status.lock().expect("status").state = PlaybackState::Stopped;
        self.record("stop")
    }
    fn seek(&self, _position: Duration) -> Result<()> {
        self.record("seek")
    }
    fn set_volume(&self, _volume: f32) -> Result<()> {
        self.record("set_volume")
    }
    fn set_mute(&self, _muted: bool) -> Result<()> {
        self.record("set_mute")
    }
    fn status(&self) -> Result<CastStatus> {
        Ok(self.status.lock().expect("status").clone())
    }
}

fn next_state(session: &RendererSession) -> PlaybackState {
    loop {
        match session.events().recv_blocking().expect("event") {
            SessionEvent::StateChanged(state) => return state,
            SessionEvent::Ended => panic!("a user stop must not be reported as an end"),
            _ => {}
        }
    }
}

#[test]
fn session_polls_and_forwards_commands() {
    let renderer = Arc::new(ScriptedRenderer::default());
    let session = RendererSession::start(
        Arc::clone(&renderer) as Arc<dyn Renderer>,
        Duration::from_millis(20),
    )
    .expect("session starts");
    assert_eq!(next_state(&session), PlaybackState::Stopped);

    let media = CastMedia {
        url: "http://h/1".to_owned(),
        ..CastMedia::default()
    };
    session.load(&media, Duration::ZERO, true).expect("load");
    assert_eq!(next_state(&session), PlaybackState::Playing);

    session.stop().expect("stop");
    assert_eq!(next_state(&session), PlaybackState::Stopped);
    assert_eq!(
        *renderer.calls.lock().expect("calls"),
        vec!["load".to_owned(), "stop".to_owned()]
    );
}
