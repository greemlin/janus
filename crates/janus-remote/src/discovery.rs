//! LAN discovery via mDNS (DNS-SD). Each Janus host advertises a
//! `_janus._udp.local.` service carrying its device id and QUIC port so peers on
//! the same network can find each other without typing an address.

use crate::identity::DeviceId;
use mdns_sd::{ServiceDaemon, ServiceInfo};
use std::collections::HashMap;

pub const SERVICE_TYPE: &str = "_janus._udp.local.";

/// A peer discovered on the local network.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscoveredPeer {
    pub device_id: Option<DeviceId>,
    pub name: String,
    pub addresses: Vec<std::net::IpAddr>,
    pub port: u16,
}

/// Handle that keeps a service advertised until dropped.
pub struct Advertiser {
    daemon: ServiceDaemon,
    fullname: String,
}

impl Advertiser {
    /// Advertise this host on the LAN.
    pub fn advertise(instance: &str, device_id: &DeviceId, port: u16) -> anyhow::Result<Self> {
        let daemon = ServiceDaemon::new()?;
        let host = format!("{}.local.", sanitize(instance));
        let mut props: HashMap<String, String> = HashMap::new();
        props.insert("id".into(), device_id.to_hex());
        props.insert("name".into(), instance.to_string());

        let service = ServiceInfo::new(
            SERVICE_TYPE,
            instance,
            &host,
            "",
            port,
            props,
        )?
        .enable_addr_auto();
        let fullname = service.get_fullname().to_string();
        daemon.register(service)?;
        Ok(Self { daemon, fullname })
    }
}

impl Drop for Advertiser {
    fn drop(&mut self) {
        let _ = self.daemon.unregister(&self.fullname);
    }
}

fn sanitize(s: &str) -> String {
    s.chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect()
}

/// Browse the LAN for peers for up to `duration`, returning what was found.
pub async fn browse(duration: std::time::Duration) -> anyhow::Result<Vec<DiscoveredPeer>> {
    let daemon = ServiceDaemon::new()?;
    let receiver = daemon.browse(SERVICE_TYPE)?;
    let mut peers: Vec<DiscoveredPeer> = Vec::new();
    let deadline = tokio::time::Instant::now() + duration;

    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, tokio::task::spawn_blocking({
            let receiver = receiver.clone();
            move || receiver.recv()
        })).await {
            Ok(Ok(Ok(event))) => {
                if let mdns_sd::ServiceEvent::ServiceResolved(info) = event {
                    let device_id = info.get_property_val_str("id").and_then(DeviceId::from_hex);
                    let name = info
                        .get_property_val_str("name")
                        .map(|s| s.to_string())
                        .unwrap_or_else(|| info.get_fullname().to_string());
                    peers.push(DiscoveredPeer {
                        device_id,
                        name,
                        addresses: info.get_addresses().iter().cloned().collect(),
                        port: info.get_port(),
                    });
                }
            }
            _ => break,
        }
    }
    let _ = daemon.shutdown();
    Ok(peers)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_names() {
        assert_eq!(sanitize("Nick's Mac!"), "Nick-s-Mac-");
    }
}
