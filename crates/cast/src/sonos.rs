//! Sonos: zone groups, grouping, group volume and queue-based playback.
//!
//! Sonos speakers are UPnP zone players. Playback is always driven through the AVTransport
//! of the group coordinator; other members follow it. Grouping is done by pointing a
//! member's transport at `x-rincon:<coordinator uuid>` and ungrouping with
//! `BecomeCoordinatorOfStandaloneGroup`. Sonos does not implement
//! `SetNextAVTransportURI`; gapless playback uses the speaker queue
//! (`x-rincon-queue:<uuid>#0`) with `AddURIToQueue` instead.

// Rust guideline compliant 2026-10-09

use std::net::IpAddr;
use std::sync::Mutex;
use std::time::Duration;

use crate::description::{
    AV_TRANSPORT, CONNECTION_MANAGER, DeviceDescription, RENDERING_CONTROL, fetch,
};
use crate::didl::{didl_lite, protocol_info};
use crate::error::{Error, Result};
use crate::http::Http;
use crate::net::url_host;
use crate::renderer::{
    Capabilities, CastMedia, CastStatus, Renderer, RendererKind, volume_percent,
};
use crate::upnp::{
    AvTransport, ConnectionManager, RenderingControl, ServiceClient, parse_bool, parse_u8,
    sink_mimes,
};
use crate::xml::Element;

/// Service type prefix of the Sonos ZoneGroupTopology service.
pub const ZONE_GROUP_TOPOLOGY: &str = "urn:schemas-upnp-org:service:ZoneGroupTopology:";
/// Service type prefix of the Sonos GroupRenderingControl service.
pub const GROUP_RENDERING_CONTROL: &str = "urn:schemas-upnp-org:service:GroupRenderingControl:";

/// A speaker within a zone group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneMember {
    /// Speaker id, e.g. `RINCON_000E58A0B1C201400`.
    pub uuid: String,
    /// Room name.
    pub name: String,
    /// Device description URL.
    pub location: String,
    /// Speaker IP address (from the location).
    pub address: Option<IpAddr>,
    /// Hidden members such as bonded surrounds or subwoofers.
    pub invisible: bool,
}

/// A Sonos zone group: a coordinator and the speakers following it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ZoneGroup {
    /// Group id.
    pub id: String,
    /// UUID of the coordinator speaker.
    pub coordinator: String,
    /// All members, coordinator included.
    pub members: Vec<ZoneMember>,
}

impl ZoneGroup {
    /// The coordinator's member entry.
    #[must_use]
    pub fn coordinator_member(&self) -> Option<&ZoneMember> {
        self.members.iter().find(|m| m.uuid == self.coordinator)
    }

    /// A display name: the coordinator room, plus the number of other visible rooms.
    #[must_use]
    pub fn name(&self) -> String {
        let base = self
            .coordinator_member()
            .map_or("Sonos", |m| m.name.as_str());
        let others = self
            .members
            .iter()
            .filter(|m| !m.invisible && m.uuid != self.coordinator)
            .count();
        if others == 0 {
            base.to_owned()
        } else {
            format!("{base} + {others}")
        }
    }

    /// Returns true when the speaker `uuid` belongs to this group.
    #[must_use]
    pub fn contains(&self, uuid: &str) -> bool {
        self.members.iter().any(|m| m.uuid == uuid)
    }
}

/// Parses the `ZoneGroupState` document returned by `GetZoneGroupState`.
///
/// Accepts both the modern `<ZoneGroupState><ZoneGroups>…` and the legacy
/// `<ZoneGroups>…` root. Satellite speakers nested in members are included as invisible.
///
/// # Errors
///
/// Returns an XML error when the document is malformed or has no `ZoneGroups`.
pub fn parse_zone_group_state(xml: &str) -> Result<Vec<ZoneGroup>> {
    let root = Element::parse(xml)?;
    let groups = root
        .find("ZoneGroups")
        .ok_or_else(|| Error::xml("no ZoneGroups element"))?;
    Ok(groups
        .children_named("ZoneGroup")
        .map(|group| {
            let mut members = Vec::new();
            for member in group.children_named("ZoneGroupMember") {
                members.push(parse_member(member, false));
                for satellite in member.children_named("Satellite") {
                    members.push(parse_member(satellite, true));
                }
            }
            ZoneGroup {
                id: group.attr("ID").unwrap_or_default().to_owned(),
                coordinator: group.attr("Coordinator").unwrap_or_default().to_owned(),
                members,
            }
        })
        .collect())
}

fn parse_member(element: &Element, satellite: bool) -> ZoneMember {
    let location = element.attr("Location").unwrap_or_default().to_owned();
    ZoneMember {
        uuid: element.attr("UUID").unwrap_or_default().to_owned(),
        name: element.attr("ZoneName").unwrap_or_default().to_owned(),
        address: url_host(&location),
        location,
        invisible: satellite || element.attr("Invisible") == Some("1"),
    }
}

/// One Sonos speaker and its UPnP services.
#[derive(Debug, Clone)]
pub struct SonosSpeaker {
    udn: String,
    name: String,
    location: String,
    timeout: Duration,
    av: AvTransport,
    rc: RenderingControl,
    group_rc: Option<ServiceClient>,
    topology: Option<ServiceClient>,
    connection: Option<ConnectionManager>,
}

impl SonosSpeaker {
    /// Creates a speaker handle from its device description.
    ///
    /// # Errors
    ///
    /// Returns an `is_unsupported` error when AVTransport or RenderingControl is missing.
    pub fn new(description: &DeviceDescription, timeout: Duration) -> Result<Self> {
        let http = Http::new(timeout);
        let client = |prefix: &str| {
            description
                .service(prefix)
                .map(|s| ServiceClient::from_parts(http.clone(), &s.control_url, &s.service_type))
        };
        let av = client(AV_TRANSPORT).ok_or_else(|| Error::unsupported("no AVTransport"))?;
        let rc =
            client(RENDERING_CONTROL).ok_or_else(|| Error::unsupported("no RenderingControl"))?;
        Ok(Self {
            udn: description.udn.clone(),
            name: description.display_name().to_owned(),
            location: description.location.clone(),
            timeout,
            av: AvTransport::new(av),
            rc: RenderingControl::new(rc),
            group_rc: client(GROUP_RENDERING_CONTROL),
            topology: client(ZONE_GROUP_TOPOLOGY),
            connection: client(CONNECTION_MANAGER).map(ConnectionManager::new),
        })
    }

    /// Fetches the description at `location` and creates a speaker handle.
    ///
    /// # Errors
    ///
    /// Returns an error when the description cannot be fetched or lacks required services.
    pub fn connect(location: &str, timeout: Duration) -> Result<Self> {
        Self::new(&fetch(location, timeout)?, timeout)
    }

    /// The speaker id (`RINCON_…`).
    #[must_use]
    pub fn uuid(&self) -> &str {
        self.udn.strip_prefix("uuid:").unwrap_or(&self.udn)
    }

    /// The room name.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The device description URL.
    #[must_use]
    pub fn location(&self) -> &str {
        &self.location
    }

    /// The speaker's AVTransport.
    #[must_use]
    pub fn av_transport(&self) -> &AvTransport {
        &self.av
    }

    /// Reads the household's zone groups from this speaker.
    ///
    /// # Errors
    ///
    /// Returns an error when the speaker has no topology service or the call fails.
    pub fn zone_groups(&self) -> Result<Vec<ZoneGroup>> {
        let topology = self
            .topology
            .as_ref()
            .ok_or_else(|| Error::unsupported("no ZoneGroupTopology"))?;
        let out = topology.call("GetZoneGroupState", &[])?;
        let state = out
            .get("ZoneGroupState")
            .ok_or_else(|| Error::protocol("GetZoneGroupState returned no state"))?;
        parse_zone_group_state(state)
    }

    /// The zone group this speaker belongs to.
    ///
    /// # Errors
    ///
    /// Returns an error when the topology cannot be read or does not list this speaker.
    pub fn group(&self) -> Result<ZoneGroup> {
        let uuid = self.uuid().to_owned();
        self.zone_groups()?
            .into_iter()
            .find(|g| g.contains(&uuid))
            .ok_or_else(|| Error::protocol("speaker is not part of any zone group"))
    }

    /// Makes this speaker join the group coordinated by `coordinator_uuid`.
    ///
    /// # Errors
    ///
    /// Returns an error when the speaker rejects the request.
    pub fn join(&self, coordinator_uuid: &str) -> Result<()> {
        self.av.set_uri(&format!("x-rincon:{coordinator_uuid}"), "")
    }

    /// Removes this speaker from its group, making it a standalone coordinator.
    ///
    /// # Errors
    ///
    /// Returns an error when the speaker rejects the request.
    pub fn leave(&self) -> Result<()> {
        self.av
            .client()
            .call("BecomeCoordinatorOfStandaloneGroup", &[("InstanceID", "0")])
            .map(drop)
    }

    /// Reads this speaker's own volume (`0..=100`).
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn volume(&self) -> Result<u8> {
        self.rc.volume()
    }

    /// Sets this speaker's own volume (`0..=100`).
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn set_volume(&self, volume: u8) -> Result<()> {
        self.rc.set_volume(volume)
    }

    /// Reads this speaker's own mute state.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn mute(&self) -> Result<bool> {
        self.rc.mute()
    }

    /// Sets this speaker's own mute state.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn set_mute(&self, muted: bool) -> Result<()> {
        self.rc.set_mute(muted)
    }

    fn group_rc(&self) -> Result<&ServiceClient> {
        self.group_rc
            .as_ref()
            .ok_or_else(|| Error::unsupported("no GroupRenderingControl"))
    }

    /// Reads the group volume; call on the coordinator.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails (e.g. this speaker is not a coordinator).
    pub fn group_volume(&self) -> Result<u8> {
        parse_u8(
            &self
                .group_rc()?
                .call("GetGroupVolume", &[("InstanceID", "0")])?,
            "CurrentVolume",
        )
    }

    /// Sets the group volume, keeping the members' relative levels; call on the coordinator.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails (e.g. this speaker is not a coordinator).
    pub fn set_group_volume(&self, volume: u8) -> Result<()> {
        let grc = self.group_rc()?;
        // The snapshot captures the members' volume ratios that SetGroupVolume scales.
        grc.call("SnapshotGroupVolume", &[("InstanceID", "0")])?;
        let value = volume.min(100).to_string();
        grc.call(
            "SetGroupVolume",
            &[("InstanceID", "0"), ("DesiredVolume", &value)],
        )
        .map(drop)
    }

    /// Reads the group mute state; call on the coordinator.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn group_mute(&self) -> Result<bool> {
        let out = self
            .group_rc()?
            .call("GetGroupMute", &[("InstanceID", "0")])?;
        Ok(parse_bool(out.get("CurrentMute").map(String::as_str)))
    }

    /// Sets the group mute state; call on the coordinator.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn set_group_mute(&self, muted: bool) -> Result<()> {
        let value = if muted { "1" } else { "0" };
        self.group_rc()?
            .call(
                "SetGroupMute",
                &[("InstanceID", "0"), ("DesiredMute", value)],
            )
            .map(drop)
    }

    /// Empties the speaker queue.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn clear_queue(&self) -> Result<()> {
        self.av
            .client()
            .call("RemoveAllTracksFromQueue", &[("InstanceID", "0")])
            .map(drop)
    }

    /// Appends a URI to the queue and returns the queue's new length.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn enqueue(&self, uri: &str, metadata: &str) -> Result<u32> {
        let out = self.av.client().call(
            "AddURIToQueue",
            &[
                ("InstanceID", "0"),
                ("EnqueuedURI", uri),
                ("EnqueuedURIMetaData", metadata),
                ("DesiredFirstTrackNumberEnqueued", "0"),
                ("EnqueueAsNext", "0"),
            ],
        )?;
        Ok(out
            .get("NewQueueLength")
            .and_then(|v| v.trim().parse().ok())
            .unwrap_or(0))
    }

    /// Removes `count` tracks starting at 1-based `start` from the queue.
    ///
    /// # Errors
    ///
    /// Returns an error when the call fails.
    pub fn remove_from_queue(&self, start: u32, count: u32) -> Result<()> {
        let start = start.to_string();
        let count = count.to_string();
        self.av
            .client()
            .call(
                "RemoveTrackRangeFromQueue",
                &[
                    ("InstanceID", "0"),
                    ("UpdateID", "0"),
                    ("StartingIndex", &start),
                    ("NumberOfTracks", &count),
                ],
            )
            .map(drop)
    }
}

/// Playback on a Sonos group, driven through its coordinator's queue.
#[derive(Debug)]
pub struct SonosRenderer {
    id: String,
    name: String,
    coordinator: SonosSpeaker,
    formats: Vec<String>,
    /// Number of tracks this renderer put in the queue since the last load.
    queue_len: Mutex<u32>,
}

impl SonosRenderer {
    /// Creates a renderer for the group that the described speaker belongs to.
    ///
    /// When the speaker is not its group's coordinator, the coordinator's description is
    /// fetched and all transport commands go there.
    ///
    /// # Errors
    ///
    /// Returns an error when the speaker or its coordinator cannot be reached.
    pub fn new(description: &DeviceDescription, timeout: Duration) -> Result<Self> {
        let speaker = SonosSpeaker::new(description, timeout)?;
        let (coordinator, name) = match speaker.group() {
            Ok(group) if group.coordinator != speaker.uuid() => {
                let location = group
                    .coordinator_member()
                    .map(|m| m.location.clone())
                    .ok_or_else(|| Error::protocol("coordinator missing from its group"))?;
                (
                    SonosSpeaker::connect(&location, speaker.timeout)?,
                    group.name(),
                )
            }
            Ok(group) => (speaker, group.name()),
            Err(_) => {
                let name = speaker.name().to_owned();
                (speaker, name)
            }
        };
        let formats = coordinator
            .connection
            .as_ref()
            .and_then(|cm| cm.sink_protocol_info().ok())
            .map(|infos| sink_mimes(&infos))
            .unwrap_or_default();
        Ok(Self {
            id: description.udn.clone(),
            name,
            coordinator,
            formats,
            queue_len: Mutex::new(0),
        })
    }

    /// The coordinator speaker that receives transport commands.
    #[must_use]
    pub fn coordinator(&self) -> &SonosSpeaker {
        &self.coordinator
    }

    fn metadata(media: &CastMedia) -> String {
        didl_lite(media, &protocol_info(&media.mime, media.transcoded))
    }

    fn queue_len(&self) -> std::sync::MutexGuard<'_, u32> {
        self.queue_len.lock().expect("Sonos queue lock poisoned")
    }
}

impl Renderer for SonosRenderer {
    fn kind(&self) -> RendererKind {
        RendererKind::Sonos
    }

    fn id(&self) -> &str {
        &self.id
    }

    fn name(&self) -> &str {
        &self.name
    }

    fn capabilities(&self) -> Capabilities {
        Capabilities {
            gapless_next: true,
            volume: true,
            mute: true,
            seek: true,
            groups: true,
            formats: self.formats.clone(),
        }
    }

    fn load(&self, media: &CastMedia, start: Duration, autoplay: bool) -> Result<()> {
        let speaker = &self.coordinator;
        let mut len = self.queue_len();
        speaker.clear_queue()?;
        *len = 0;
        speaker.enqueue(&media.url, &Self::metadata(media))?;
        *len = 1;
        speaker
            .av
            .set_uri(&format!("x-rincon-queue:{}#0", speaker.uuid()), "")?;
        speaker.av.seek_track(1)?;
        if autoplay || !start.is_zero() {
            speaker.av.play()?;
        }
        if !start.is_zero() {
            speaker.av.seek(start)?;
            if !autoplay {
                speaker.av.pause()?;
            }
        }
        Ok(())
    }

    fn set_next(&self, media: Option<&CastMedia>) -> Result<()> {
        let speaker = &self.coordinator;
        let mut len = self.queue_len();
        let current = speaker.av.position_info()?.track.max(1);
        if *len > current {
            speaker.remove_from_queue(current + 1, *len - current)?;
            *len = current;
        }
        if let Some(media) = media {
            speaker.enqueue(&media.url, &Self::metadata(media))?;
            *len = current + 1;
        }
        Ok(())
    }

    fn play(&self) -> Result<()> {
        self.coordinator.av.play()
    }

    fn pause(&self) -> Result<()> {
        self.coordinator.av.pause()
    }

    fn stop(&self) -> Result<()> {
        self.coordinator.av.stop()
    }

    fn seek(&self, position: Duration) -> Result<()> {
        self.coordinator.av.seek(position)
    }

    fn set_volume(&self, volume: f32) -> Result<()> {
        self.coordinator.set_group_volume(volume_percent(volume))
    }

    fn set_mute(&self, muted: bool) -> Result<()> {
        self.coordinator.set_group_mute(muted)
    }

    fn status(&self) -> Result<CastStatus> {
        let speaker = &self.coordinator;
        let transport = speaker.av.transport_info()?;
        let position = speaker.av.position_info()?;
        Ok(CastStatus {
            state: transport.playback_state(),
            position: position.rel_time.unwrap_or_default(),
            duration: position.duration,
            volume: speaker.group_volume().ok().map(|v| f32::from(v) / 100.0),
            muted: speaker.group_mute().ok(),
            current_url: position.uri,
        })
    }
}
