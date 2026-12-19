//! Sonos zone group topology parsing.

// Rust guideline compliant 2026-10-09

use overture_cast::soap;
use overture_cast::sonos::parse_zone_group_state;

const ZONE_GROUP_STATE: &str = r#"<ZoneGroupState><ZoneGroups>
<ZoneGroup Coordinator="RINCON_000E58A0B1C201400" ID="RINCON_000E58A0B1C201400:1234">
  <ZoneGroupMember UUID="RINCON_000E58A0B1C201400" Location="http://192.168.1.60:1400/xml/device_description.xml" ZoneName="Living Room" SoftwareVersion="78.1-52020">
    <Satellite UUID="RINCON_000E58A0B1C2SUB01" Location="http://192.168.1.63:1400/xml/device_description.xml" ZoneName="Living Room" HTSatChanMapSet="RINCON_000E58A0B1C201400:LF,RF;RINCON_000E58A0B1C2SUB01:SW" Invisible="1"/>
  </ZoneGroupMember>
  <ZoneGroupMember UUID="RINCON_000E58A0B1C201401" Location="http://192.168.1.61:1400/xml/device_description.xml" ZoneName="Kitchen"/>
</ZoneGroup>
<ZoneGroup Coordinator="RINCON_000E58A0B1C201402" ID="RINCON_000E58A0B1C201402:99">
  <ZoneGroupMember UUID="RINCON_000E58A0B1C201402" Location="http://192.168.1.62:1400/xml/device_description.xml" ZoneName="Bed &amp; Bath"/>
  <ZoneGroupMember UUID="RINCON_000E58A0B1C201403" Location="http://192.168.1.64:1400/xml/device_description.xml" ZoneName="Bedroom R" Invisible="1"/>
</ZoneGroup>
</ZoneGroups><VanishedDevices/></ZoneGroupState>"#;

#[test]
fn parses_groups_members_and_satellites() {
    let groups = parse_zone_group_state(ZONE_GROUP_STATE).expect("valid topology");
    assert_eq!(groups.len(), 2);

    let living = &groups[0];
    assert_eq!(living.coordinator, "RINCON_000E58A0B1C201400");
    assert_eq!(living.members.len(), 3);
    let coordinator = living.coordinator_member().expect("coordinator member");
    assert_eq!(coordinator.name, "Living Room");
    assert_eq!(
        coordinator.address,
        Some("192.168.1.60".parse().expect("ip"))
    );
    assert!(!coordinator.invisible);
    let sub = living
        .members
        .iter()
        .find(|m| m.uuid.ends_with("SUB01"))
        .expect("satellite");
    assert!(sub.invisible);
    assert!(living.contains("RINCON_000E58A0B1C201401"));
    assert!(!living.contains("RINCON_000E58A0B1C201402"));
    // The satellite is invisible, so only the Kitchen counts as an extra room.
    assert_eq!(living.name(), "Living Room + 1");

    let bedroom = &groups[1];
    assert_eq!(bedroom.members[0].name, "Bed & Bath");
    assert!(bedroom.members[1].invisible);
}

#[test]
fn parses_legacy_root() {
    let legacy = r#"<ZoneGroups><ZoneGroup Coordinator="RINCON_A" ID="RINCON_A:1"><ZoneGroupMember UUID="RINCON_A" Location="http://10.0.0.5:1400/xml/device_description.xml" ZoneName="Office"/></ZoneGroup></ZoneGroups>"#;
    let groups = parse_zone_group_state(legacy).expect("legacy topology");
    assert_eq!(groups.len(), 1);
    assert_eq!(
        groups[0].coordinator_member().map(|m| m.name.as_str()),
        Some("Office")
    );
}

#[test]
fn parses_state_embedded_in_soap_response() {
    // GetZoneGroupState returns the document as escaped text inside the SOAP body; an
    // envelope for the pseudo-action "<Action>Response" has exactly that shape.
    let response = soap::envelope(
        "urn:schemas-upnp-org:service:ZoneGroupTopology:1",
        "GetZoneGroupStateResponse",
        &[("ZoneGroupState", ZONE_GROUP_STATE)],
    );
    let out = soap::parse_response(&response, "GetZoneGroupState").expect("soap response");
    let groups = parse_zone_group_state(&out["ZoneGroupState"]).expect("unescaped topology");
    assert_eq!(groups.len(), 2);
    assert_eq!(groups[1].members[0].name, "Bed & Bath");
}

#[test]
fn rejects_documents_without_groups() {
    assert!(parse_zone_group_state("<Foo/>").is_err());
    assert!(parse_zone_group_state("<ZoneGroupState><ZoneGroups>").is_err());
}
