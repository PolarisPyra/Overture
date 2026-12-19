//! The discovery registry: found, updated, lost and expired targets.

// Rust guideline compliant 2026-10-09

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use overture_cast::discovery::Registry;
use overture_cast::{DiscoveryEvent, Endpoint, RendererKind, Target};

fn cast_target(id: &str, name: &str) -> Target {
    let address = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 70));
    Target {
        id: id.to_owned(),
        kind: RendererKind::Chromecast,
        name: name.to_owned(),
        address,
        manufacturer: None,
        model: Some("Chromecast Audio".to_owned()),
        endpoint: Endpoint::Chromecast {
            addr: SocketAddr::new(address, 8009),
        },
    }
}

#[test]
fn upsert_reports_found_then_updated_only_on_change() {
    let mut registry = Registry::new();
    let target = cast_target("cast:1", "Office");
    assert_eq!(
        registry.upsert(target.clone(), None),
        Some(DiscoveryEvent::Found(target.clone()))
    );
    assert_eq!(registry.upsert(target.clone(), None), None);
    let renamed = cast_target("cast:1", "Study");
    assert_eq!(
        registry.upsert(renamed.clone(), None),
        Some(DiscoveryEvent::Updated(renamed.clone()))
    );
    assert_eq!(registry.get("cast:1"), Some(&renamed));
}

#[test]
fn remove_and_expire() {
    let mut registry = Registry::new();
    let now = Instant::now();
    registry.upsert(
        cast_target("a", "Alpha"),
        Some(now + Duration::from_secs(10)),
    );
    registry.upsert(cast_target("b", "beta"), None);
    registry.upsert(
        cast_target("c", "Gamma"),
        Some(now + Duration::from_secs(60)),
    );

    let names: Vec<String> = registry.targets().into_iter().map(|t| t.name).collect();
    assert_eq!(names, ["Alpha", "beta", "Gamma"]);

    assert_eq!(registry.expire(now), vec![]);
    assert_eq!(
        registry.expire(now + Duration::from_secs(30)),
        vec![DiscoveryEvent::Lost { id: "a".to_owned() }]
    );
    assert_eq!(
        registry.remove("b"),
        Some(DiscoveryEvent::Lost { id: "b".to_owned() })
    );
    assert_eq!(registry.remove("b"), None);

    // Refreshing extends the expiry.
    registry.upsert(
        cast_target("c", "Gamma"),
        Some(now + Duration::from_secs(600)),
    );
    assert_eq!(registry.expire(now + Duration::from_secs(300)), vec![]);
    assert_eq!(registry.targets().len(), 1);
}
