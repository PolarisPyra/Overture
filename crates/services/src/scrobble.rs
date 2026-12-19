//! Scrobbling to Last.fm, `ListenBrainz` and the providers that own remote tracks.

// Rust guideline compliant 2026-10-09

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use overture_library::{Track, TrackId};
use overture_online::TrackMeta;
use overture_online::lastfm::{self, LastFm};
use overture_online::listenbrainz::ListenBrainz;
use overture_online::scrobble::{
    Backend, ScrobblePolicy, Scrobbler, ScrobblerConfig, Status,
};
use overture_providers::PlaybackState;
use overture_system::Config;
use overture_system::secrets::SecretRef;
use overture_system::settings::ScrobbleSettings;

use crate::error::{Error, Result};
use crate::shared::{Shared, lock};
use crate::sync::ProviderSync;

/// Tracks shorter than this never scrobble (the Last.fm rule).
const MIN_SCROBBLE_LENGTH: Duration = Duration::from_secs(30);
/// Secret holding the Last.fm session key.
const LASTFM_SESSION: &str = "scrobble/lastfm/session";
/// Secret holding the `ListenBrainz` user token.
const LISTENBRAINZ_TOKEN: &str = "scrobble/listenbrainz/token";
/// Default `ListenBrainz` labs endpoint, used with a custom API URL.
const LISTENBRAINZ_LABS: &str = "https://labs.api.listenbrainz.org";

/// The scrobbling rule configured by the user.
fn policy(settings: &ScrobbleSettings) -> ScrobblePolicy {
    ScrobblePolicy {
        min_duration: MIN_SCROBBLE_LENGTH,
        min_fraction: f64::from(settings.threshold_percent.clamp(1, 100)) / 100.0,
        max_wait: Duration::from_secs(u64::from(settings.threshold_minutes.max(1)) * 60),
    }
}

/// The Last.fm client, when the user configured an API key and secret.
///
/// The key and secret come from the secret store references in
/// `config.online.lastfm_api_key` and `lastfm_api_secret`; none is built in.
pub(crate) fn lastfm_client(shared: &Shared, config: &Config) -> Result<LastFm> {
    let key = shared.secret(config.online.lastfm_api_key.as_ref())?;
    let secret = shared.secret(config.online.lastfm_api_secret.as_ref())?;
    let (Some(key), Some(secret)) = (key, secret) else {
        return Err(Error::invalid(
            "Last.fm needs an API key and secret from https://www.last.fm/api/account/create",
        ));
    };
    let client = LastFm::new(lastfm::Credentials::new(key, secret));
    Ok(match &shared.endpoints.lastfm {
        Some((api, auth)) => client.with_endpoints(api.clone(), auth.clone()),
        None => client,
    })
}

/// What the scrobble services know about a track.
#[must_use]
pub fn track_meta(track: &Track) -> TrackMeta {
    let text = |value: &str| Some(value.to_owned()).filter(|v| !v.is_empty());
    TrackMeta {
        artist: track.artist.to_string(),
        title: track.title.to_string(),
        album: text(&track.album),
        album_artist: text(&track.album_artist),
        duration: Some(track.duration).filter(|d| !d.is_zero()),
        track_number: track.track_no,
        recording_mbid: track.musicbrainz.recording.as_deref().map(str::to_owned),
        release_mbid: track.musicbrainz.release.as_deref().map(str::to_owned),
        artist_mbids: track
            .musicbrainz
            .artist
            .as_deref()
            .map(|mbid| vec![mbid.to_owned()])
            .unwrap_or_default(),
    }
}

/// A Last.fm sign-in in progress: open [`LastFmAuth::url`], then call
/// [`Scrobbling::finish_lastfm_auth`] once the user approved.
#[derive(Clone)]
pub struct LastFmAuth {
    token: String,
    url: String,
}

impl fmt::Debug for LastFmAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LastFmAuth").finish_non_exhaustive()
    }
}

impl LastFmAuth {
    /// The page where the user grants access.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }
}

/// Listening time of the current provider track, for the provider's own play count.
#[derive(Debug)]
struct ProviderPlay {
    track: TrackId,
    length: Option<Duration>,
    listened: Duration,
    running_since: Option<Instant>,
    reported: bool,
}

impl ProviderPlay {
    fn listened(&self, now: Instant) -> Duration {
        self.listened
            + self
                .running_since
                .map_or(Duration::ZERO, |since| now.saturating_duration_since(since))
    }
}

struct Inner {
    shared: Arc<Shared>,
    sync: ProviderSync,
    scrobbler: Mutex<Option<Scrobbler>>,
    play: Mutex<Option<ProviderPlay>>,
}

/// Sends listens to Last.fm and `ListenBrainz` and plays of remote tracks to their provider.
///
/// Feed it playback events: [`Scrobbling::track_started`], [`Scrobbling::progress`],
/// [`Scrobbling::paused`], [`Scrobbling::resumed`] and [`Scrobbling::track_ended`].
/// Listens wait in a persistent queue while offline. The Last.fm API key and secret come
/// from [`overture_system::settings::OnlineSettings::lastfm_api_key`] and
/// `lastfm_api_secret` (secret store references the user fills in); none is built in.
#[derive(Clone)]
pub struct Scrobbling {
    inner: Arc<Inner>,
}

impl fmt::Debug for Scrobbling {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Scrobbling")
            .field("status", &self.status())
            .finish_non_exhaustive()
    }
}

impl Scrobbling {
    pub(crate) fn new(shared: Arc<Shared>, sync: ProviderSync) -> Result<Self> {
        let config = shared.config();
        let mut scrobbler_config =
            ScrobblerConfig::new(shared.paths.state_dir.join("scrobbles.json"));
        scrobbler_config.policy = policy(&config.scrobbling);
        let this = Self {
            inner: Arc::new(Inner {
                shared,
                sync,
                scrobbler: Mutex::new(None),
                play: Mutex::new(None),
            }),
        };
        scrobbler_config.backends = this.backends(&config);
        *lock(&this.inner.scrobbler) = Some(Scrobbler::start(scrobbler_config)?);
        Ok(this)
    }

    fn shared(&self) -> &Shared {
        &self.inner.shared
    }

    fn lastfm_client(&self, config: &Config) -> Result<LastFm> {
        lastfm_client(self.shared(), config)
    }

    fn listenbrainz_client(&self, token: String, api_url: &str) -> ListenBrainz {
        let labs = self
            .shared()
            .endpoints
            .listenbrainz_labs
            .clone()
            .unwrap_or_else(|| LISTENBRAINZ_LABS.to_owned());
        ListenBrainz::new(token).with_endpoints(api_url, labs)
    }

    /// The enabled backends with their stored credentials; incomplete ones are skipped.
    fn backends(&self, config: &Config) -> Vec<Backend> {
        let settings = &config.scrobbling;
        let mut backends = Vec::new();
        if settings.lastfm.enabled
            && let Ok(client) = self.lastfm_client(config)
            && let Ok(Some(session_key)) = self.shared().secret(settings.lastfm.session_key.as_ref())
        {
            backends.push(Backend::LastFm {
                client,
                session_key,
            });
        }
        if settings.listenbrainz.enabled
            && let Ok(Some(token)) = self.shared().secret(settings.listenbrainz.token.as_ref())
        {
            backends.push(Backend::ListenBrainz(
                self.listenbrainz_client(token, &settings.listenbrainz.api_url),
            ));
        }
        backends
    }

    /// Applies changed scrobbling settings and credentials.
    pub(crate) fn reconfigure(&self) {
        let config = self.shared().config();
        let backends = self.backends(&config);
        if let Some(scrobbler) = &*lock(&self.inner.scrobbler) {
            scrobbler.set_policy(policy(&config.scrobbling));
            scrobbler.set_backends(backends);
        }
    }

    fn with_scrobbler(&self, action: impl FnOnce(&Scrobbler)) {
        if let Some(scrobbler) = &*lock(&self.inner.scrobbler) {
            action(scrobbler);
        }
    }

    /// Queue size, submissions and the last error, or `None` when scrobbling is off.
    #[must_use]
    pub fn status(&self) -> Option<Status> {
        lock(&self.inner.scrobbler).as_ref().map(Scrobbler::status)
    }

    /// `track` started playing; the previous one scrobbles if it was heard long enough.
    pub fn track_started(&self, track: &Track) {
        self.finish_provider_play(Instant::now());
        let lastfm_now_playing = self.shared().with_config(|config| {
            !config.scrobbling.lastfm.enabled || config.scrobbling.lastfm.now_playing
        });
        if lastfm_now_playing || self.shared().with_config(|c| c.scrobbling.listenbrainz.enabled) {
            self.with_scrobbler(|scrobbler| scrobbler.track_started(track_meta(track)));
        }
        if track.is_remote() {
            *lock(&self.inner.play) = Some(ProviderPlay {
                track: track.id,
                length: Some(track.duration).filter(|d| !d.is_zero()),
                listened: Duration::ZERO,
                running_since: Some(Instant::now()),
                reported: false,
            });
            self.report(track.id, PlaybackState::Started, Duration::ZERO);
        }
    }

    /// The playback position moved; scrobbles as soon as the threshold is reached.
    pub fn progress(&self, position: Duration) {
        self.with_scrobbler(Scrobbler::tick);
        let now = Instant::now();
        let policy = self.shared().with_config(|config| policy(&config.scrobbling));
        let mut play = lock(&self.inner.play);
        if let Some(play) = play.as_mut()
            && !play.reported
            && policy.is_met(play.length, play.listened(now))
        {
            play.reported = true;
            let track = play.track;
            drop(self.inner.sync.report_playback(track, PlaybackState::Completed, position));
        }
    }

    /// Playback paused at `position`.
    pub fn paused(&self, position: Duration) {
        self.with_scrobbler(Scrobbler::paused);
        let now = Instant::now();
        let track = {
            let mut play = lock(&self.inner.play);
            play.as_mut().map(|play| {
                play.listened = play.listened(now);
                play.running_since = None;
                play.track
            })
        };
        if let Some(track) = track {
            self.report(track, PlaybackState::Paused, position);
        }
    }

    /// Playback resumed.
    pub fn resumed(&self) {
        self.with_scrobbler(Scrobbler::resumed);
        if let Some(play) = lock(&self.inner.play).as_mut()
            && play.running_since.is_none()
        {
            play.running_since = Some(Instant::now());
        }
    }

    /// The current track ended or playback stopped; it scrobbles if it qualified.
    pub fn track_ended(&self) {
        self.with_scrobbler(Scrobbler::stopped);
        self.finish_provider_play(Instant::now());
    }

    fn finish_provider_play(&self, now: Instant) {
        let Some(play) = lock(&self.inner.play).take() else {
            return;
        };
        let listened = play.listened(now);
        let policy = self.shared().with_config(|config| policy(&config.scrobbling));
        let state = if !play.reported && policy.is_met(play.length, listened) {
            PlaybackState::Completed
        } else {
            PlaybackState::Stopped
        };
        self.report(play.track, state, listened);
    }

    fn report(&self, track: TrackId, state: PlaybackState, position: Duration) {
        // Failures arrive as write-back events; scrobbling itself never fails playback.
        drop(self.inner.sync.report_playback(track, state, position));
    }

    /// Sends a love or unlove to Last.fm when love syncing is enabled.
    pub fn love(&self, track: &Track, loved: bool) {
        let sync_loves = self.shared().with_config(|config| {
            config.scrobbling.lastfm.enabled && config.scrobbling.lastfm.sync_loves
        });
        if sync_loves {
            self.with_scrobbler(|scrobbler| scrobbler.love(track_meta(track), loved));
        }
    }

    /// Sends queued listens now instead of waiting for the retry timer.
    pub fn flush(&self) {
        self.with_scrobbler(Scrobbler::flush);
    }

    /// Starts the Last.fm desktop sign-in.
    ///
    /// # Errors
    ///
    /// Returns an invalid error when no Last.fm API key and secret are configured,
    /// and network errors.
    pub fn begin_lastfm_auth(&self) -> Result<LastFmAuth> {
        let client = self.lastfm_client(&self.shared().config())?;
        let token = client.get_token()?;
        let url = client.auth_url(&token);
        Ok(LastFmAuth { token, url })
    }

    /// Completes the Last.fm sign-in after the user approved access; returns the user name.
    ///
    /// The session key goes to the secret store and Last.fm scrobbling is enabled.
    ///
    /// # Errors
    ///
    /// Returns an auth error when the user did not approve, and network or storage errors.
    pub fn finish_lastfm_auth(&self, auth: &LastFmAuth) -> Result<String> {
        let client = self.lastfm_client(&self.shared().config())?;
        let session = client.get_session(&auth.token)?;
        let name = SecretRef::new(LASTFM_SESSION);
        self.shared().secrets.set(&name, &session.key)?;
        let user = session.name.clone();
        self.shared().change_config(|config| {
            let lastfm = &mut config.scrobbling.lastfm;
            lastfm.enabled = true;
            lastfm.username.clone_from(&user);
            lastfm.session_key = Some(name);
        })?;
        self.reconfigure();
        Ok(session.name)
    }

    /// Forgets the Last.fm session and stops scrobbling there.
    ///
    /// # Errors
    ///
    /// Returns storage errors.
    pub fn sign_out_lastfm(&self) -> Result<()> {
        self.shared().secrets.delete(&SecretRef::new(LASTFM_SESSION))?;
        self.shared().change_config(|config| {
            let lastfm = &mut config.scrobbling.lastfm;
            lastfm.enabled = false;
            lastfm.username.clear();
            lastfm.session_key = None;
        })?;
        self.reconfigure();
        Ok(())
    }

    /// Checks a `ListenBrainz` user token, stores it and enables `ListenBrainz`;
    /// returns the user name.
    ///
    /// # Errors
    ///
    /// Returns an invalid error when the server rejects the token, and network or
    /// storage errors.
    pub fn connect_listenbrainz(&self, token: &str) -> Result<String> {
        let api_url = self.shared().with_config(|c| c.scrobbling.listenbrainz.api_url.clone());
        let info = self
            .listenbrainz_client(token.to_owned(), &api_url)
            .validate_token()?;
        if !info.valid {
            return Err(Error::invalid("ListenBrainz did not accept the token"));
        }
        let user = info.user_name.unwrap_or_default();
        let name = SecretRef::new(LISTENBRAINZ_TOKEN);
        self.shared().secrets.set(&name, token)?;
        let stored = user.clone();
        self.shared().change_config(move |config| {
            let listenbrainz = &mut config.scrobbling.listenbrainz;
            listenbrainz.enabled = true;
            listenbrainz.username = stored;
            listenbrainz.token = Some(name);
        })?;
        self.reconfigure();
        Ok(user)
    }

    /// Forgets the `ListenBrainz` token and stops scrobbling there.
    ///
    /// # Errors
    ///
    /// Returns storage errors.
    pub fn disconnect_listenbrainz(&self) -> Result<()> {
        self.shared()
            .secrets
            .delete(&SecretRef::new(LISTENBRAINZ_TOKEN))?;
        self.shared().change_config(|config| {
            let listenbrainz = &mut config.scrobbling.listenbrainz;
            listenbrainz.enabled = false;
            listenbrainz.username.clear();
            listenbrainz.token = None;
        })?;
        self.reconfigure();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_follows_settings() {
        let settings = ScrobbleSettings {
            threshold_percent: 70,
            threshold_minutes: 2,
            ..ScrobbleSettings::default()
        };
        let policy = policy(&settings);
        let secs = Duration::from_secs;
        assert!(!policy.is_met(Some(secs(100)), secs(69)));
        assert!(policy.is_met(Some(secs(100)), secs(70)));
        assert!(policy.is_met(Some(secs(1000)), secs(120)), "capped at two minutes");
        assert!(!policy.is_met(Some(secs(20)), secs(20)), "too short to count");
    }

    #[test]
    fn builds_track_meta() {
        let track = Track {
            title: "Dogs".into(),
            artist: "Pink Floyd".into(),
            album: "Animals".into(),
            duration: Duration::from_secs(1024),
            musicbrainz: overture_library::MusicBrainz {
                artist: Some("mbid".into()),
                ..overture_library::MusicBrainz::default()
            },
            ..Track::default()
        };
        let meta = track_meta(&track);
        assert_eq!(meta.album.as_deref(), Some("Animals"));
        assert_eq!(meta.album_artist, None);
        assert_eq!(meta.artist_mbids, vec!["mbid".to_owned()]);
        assert_eq!(meta.duration, Some(Duration::from_secs(1024)));
    }

    #[test]
    fn provider_play_counts_only_running_time() {
        let start = Instant::now();
        let mut play = ProviderPlay {
            track: TrackId(1),
            length: None,
            listened: Duration::from_secs(5),
            running_since: Some(start),
            reported: false,
        };
        assert_eq!(play.listened(start + Duration::from_secs(3)), Duration::from_secs(8));
        play.running_since = None;
        assert_eq!(play.listened(start + Duration::from_secs(100)), Duration::from_secs(5));
    }
}
