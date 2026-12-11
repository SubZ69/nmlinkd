pub mod monitor;
pub mod nl80211;
pub mod queries;

use futures::TryStreamExt;
use netlink_packet_route::link::{InfoKind, LinkAttribute, LinkInfo};
use tracing::{debug, info};

use netlink_packet_route::link::LinkMessage;

use crate::Result;
use crate::mapping;
use crate::state::{self, DeviceInfo, SharedState};

/// Build a DeviceInfo from a netlink LinkMessage, or None if the interface should be ignored.
pub fn device_from_link_msg(msg: &LinkMessage) -> Option<DeviceInfo> {
    let ifindex = msg.header.index as i32;
    let flags = msg.header.flags.bits();

    let mut name = None;
    let mut mac = None;
    let mut is_wireguard = false;

    for attr in &msg.attributes {
        match attr {
            LinkAttribute::IfName(n) => name = Some(n.clone()),
            LinkAttribute::Address(bytes) => mac = Some(queries::format_mac(bytes)),
            LinkAttribute::LinkInfo(infos) => {
                for info in infos {
                    if let LinkInfo::Kind(InfoKind::Wireguard) = info {
                        is_wireguard = true;
                    }
                }
            }
            _ => {}
        }
    }

    let iface_name = name?;

    // WireGuard interfaces bypass the prefix filter
    if !is_wireguard && should_ignore_interface(&iface_name) {
        return None;
    }

    let is_wifi = !is_wireguard && is_wireless(&iface_name);

    let mut dev = DeviceInfo::new(ifindex, iface_name);
    if let Some(m) = mac {
        dev.hw_address = m;
    }
    if is_wireguard {
        dev.device_type = mapping::nm_device_type::WIREGUARD;
    } else if is_wifi {
        dev.device_type = mapping::nm_device_type::WIFI;
    }
    dev.link_flags = flags;
    dev.nm_state = mapping::netlink_flags_to_nm_device(flags, false, false);
    Some(dev)
}

/// Check if interface is a cfg80211 (Wi-Fi) device.
fn is_wireless(iface_name: &str) -> bool {
    std::path::Path::new("/sys/class/net")
        .join(iface_name)
        .join("phy80211")
        .exists()
}

/// Check if interface should be ignored (virtual interfaces, containers, etc.)
pub fn should_ignore_interface(name: &str) -> bool {
    const IGNORED_PREFIXES: &[&str] = &[
        "lo",        // loopback
        "docker",    // docker networks
        "veth",      // virtual ethernet (containers)
        "br-",       // docker bridges
        "virbr",     // libvirt bridges
        "vnet",      // libvirt tap devices
        "tun",       // TUN devices
        "tap",       // TAP devices
        "tailscale", // Tailscale VPN
        "podman",    // Podman container networks
    ];

    IGNORED_PREFIXES
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Load initial network state from kernel via netlink (no networkd dependency).
pub async fn load_initial_state(shared: &SharedState) -> Result<()> {
    let (conn, handle, _) = rtnetlink::new_connection()?;
    tokio::spawn(conn);

    // Store handle in shared state for reuse by all reload/query functions
    shared.write().await.netlink_handle = Some(handle.clone());

    // Load all network links
    let mut links = handle.link().get().execute();
    let mut discovered_devices = Vec::new();

    while let Some(msg) = links.try_next().await? {
        if let Some(dev) = device_from_link_msg(&msg) {
            info!(ifindex = dev.ifindex, name = %dev.name, "discovered link");
            discovered_devices.push((dev.ifindex, dev));
        }
    }

    // Insert devices into shared state
    {
        let mut state = shared.write().await;
        for (ifindex, dev) in discovered_devices {
            state.devices.insert(ifindex, dev);
        }
    }

    // Load addresses, gateways, DNS
    queries::load_initial_addresses(&handle, shared).await?;

    // Now update device states based on actual IPs
    {
        let mut state = shared.write().await;
        for dev in state.devices.values_mut() {
            let has_ipv4 = !dev.ipv4_addrs.is_empty();
            let has_ipv6 = !dev.ipv6_addrs.is_empty();
            if (has_ipv4 || has_ipv6) && dev.nm_state == mapping::nm_device_state::IP_CONFIG {
                dev.nm_state = mapping::nm_device_state::ACTIVATED;
            }
        }

        state.recompute_global_state();
    }

    refresh_wifi_info(shared).await;
    shared.write().await.wlan_radio = crate::rfkill::wlan_radio();

    Ok(())
}

/// Query nl80211 for every Wi-Fi device and store the associated BSS.
/// Devices without a link (below IP_CONFIG) can't be associated: not queried.
/// Returns the devices whose Wi-Fi info changed, as (ifindex, the access point's
/// SSID changed, the connection's SSID changed).
pub async fn refresh_wifi_info(shared: &SharedState) -> Vec<(i32, bool, bool)> {
    let wifi_devices: Vec<(i32, bool)> = shared
        .read()
        .await
        .devices
        .values()
        .filter(|d| d.device_type == mapping::nm_device_type::WIFI)
        .map(|d| (d.ifindex, d.nm_state >= mapping::nm_device_state::IP_CONFIG))
        .collect();

    let mut changed = Vec::new();
    for (ifindex, has_link) in wifi_devices {
        let info = if has_link {
            match nl80211::query_wifi_info(ifindex as u32).await {
                Some(info) => info,
                None => continue, // query failed: keep the previous info
            }
        } else {
            None
        };

        let mut state = shared.write().await;
        let Some(dev) = state.devices.get_mut(&ifindex) else {
            continue;
        };
        // The link may have gone down while nl80211 was queried.
        let info = info.filter(|_| dev.nm_state >= mapping::nm_device_state::IP_CONFIG);
        if dev.wifi != info {
            // Signal/bitrate change every few seconds: only log (re)associations loudly.
            let bss = |w: &Option<state::WifiInfo>| w.as_ref().map(|w| w.bssid.clone());
            if bss(&dev.wifi) != bss(&info) {
                info!(ifindex, iface = %dev.name, ?info, "wifi association changed");
            } else {
                debug!(ifindex, iface = %dev.name, ?info, "wifi info updated");
            }
            let ssid = |w: &Option<state::WifiInfo>| w.as_ref().map(|w| w.ssid.clone());
            let ap_changed = ssid(&dev.wifi) != ssid(&info);
            let mut profile_changed = false;
            if let Some(w) = &info {
                let key_mgmt = mapping::key_mgmt(w.privacy, w.rsn_flags);
                profile_changed = w.ssid != dev.last_ssid || key_mgmt != dev.last_key_mgmt;
                dev.last_ssid = w.ssid.clone();
                dev.last_key_mgmt = key_mgmt;
            }
            dev.wifi = info;
            changed.push((ifindex, ap_changed, profile_changed));
        }
    }
    changed
}
