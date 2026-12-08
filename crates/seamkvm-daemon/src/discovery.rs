use crate::net::SharedState;
use mdns_sd::{ServiceDaemon, ServiceEvent, ServiceInfo};
use seamkvm_core::ipc::DiscoveredPeer;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use tracing::{info, warn};

const SERVICE_TYPE: &str = "_seamkvm._tcp.local.";

pub fn detect_local_ipv4() -> Option<String> {
    let addrs = if_addrs::get_if_addrs().ok()?;
    let mut fallback = None;
    for iface in addrs {
        if iface.is_loopback() {
            continue;
        }
        if let IpAddr::V4(ip) = iface.ip() {
            if ip.is_link_local() {
                continue;
            }
            if ip.is_private() {
                return Some(ip.to_string());
            }
            if fallback.is_none() {
                fallback = Some(ip.to_string());
            }
        }
    }
    fallback
}

pub fn start_mdns(
    state: Arc<SharedState>,
    device_id: String,
    device_name: String,
    port: u16,
    width: u32,
    height: u32,
) {
    let Ok(mdns) = ServiceDaemon::new() else {
        warn!("failed to start mDNS daemon");
        return;
    };

    if let Some(ip) = state.local_ip.clone() {
        let host_label = format!("{}.local.", device_name.replace(' ', "-"));
        let w_str = width.to_string();
        let h_str = height.to_string();
        let props = [
            ("id", device_id.as_str()),
            ("name", device_name.as_str()),
            ("w", w_str.as_str()),
            ("h", h_str.as_str()),
        ];
        match ServiceInfo::new(
            SERVICE_TYPE,
            &device_name,
            &host_label,
            ip.as_str(),
            port,
            &props[..],
        ) {
            Ok(info) => {
                if let Err(e) = mdns.register(info) {
                    warn!("mDNS register failed: {e}");
                } else {
                    info!("mDNS registered {device_name} at {ip}:{port}");
                }
            }
            Err(e) => warn!("mDNS ServiceInfo error: {e}"),
        }
    }

    let Ok(receiver) = mdns.browse(SERVICE_TYPE) else {
        warn!("mDNS browse failed");
        return;
    };

    std::thread::spawn(move || {
        let mut by_fullname: HashMap<String, DiscoveredPeer> = HashMap::new();
        while let Ok(event) = receiver.recv() {
            match event {
                ServiceEvent::ServiceResolved(info) => {
                    let id = info.get_property_val_str("id").unwrap_or("").to_string();
                    if id == device_id || id.is_empty() {
                        continue;
                    }
                    let name = info
                        .get_property_val_str("name")
                        .unwrap_or(info.get_fullname())
                        .to_string();
                    let w = info
                        .get_property_val_str("w")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(1920);
                    let h = info
                        .get_property_val_str("h")
                        .and_then(|v| v.parse::<u32>().ok())
                        .unwrap_or(1080);

                    let ip = info
                        .get_addresses_v4()
                        .into_iter()
                        .next()
                        .map(|a| a.to_string());

                    if let Some(address) = ip {
                        if state.local_ip.as_deref() == Some(address.as_str())
                            && info.get_port() == port
                        {
                            continue;
                        }
                        let peer = DiscoveredPeer {
                            device_id: if id.is_empty() {
                                info.get_fullname().to_string()
                            } else {
                                id
                            },
                            name,
                            address,
                            port: info.get_port(),
                            screen_width: w,
                            screen_height: h,
                        };
                        by_fullname.insert(info.get_fullname().to_string(), peer);
                        *state.discovered_peers.lock().unwrap() =
                            by_fullname.values().cloned().collect();
                    }
                }
                ServiceEvent::ServiceRemoved(_, fullname) => {
                    if by_fullname.remove(&fullname).is_some() {
                        *state.discovered_peers.lock().unwrap() =
                            by_fullname.values().cloned().collect();
                    }
                }
                _ => {}
            }
        }
    });
}
