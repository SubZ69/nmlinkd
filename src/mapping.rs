/// NetworkManager global state (NMState).
pub mod nm_state {
    pub const DISCONNECTED: u32 = 20;
    pub const CONNECTED_LOCAL: u32 = 50;
    pub const CONNECTED_SITE: u32 = 60;
    pub const CONNECTED_GLOBAL: u32 = 70;
}

/// NetworkManager device state (NMDeviceState).
pub mod nm_device_state {
    pub const UNKNOWN: u32 = 0;
    pub const UNAVAILABLE: u32 = 20;
    pub const DISCONNECTED: u32 = 30;
    pub const PREPARE: u32 = 40;
    pub const IP_CONFIG: u32 = 70;
    pub const ACTIVATED: u32 = 100;
    pub const DEACTIVATING: u32 = 110;
}

/// NetworkManager device type (NMDeviceType).
pub mod nm_device_type {
    pub const ETHERNET: u32 = 1;
    pub const WIFI: u32 = 2;
    pub const WIREGUARD: u32 = 29;
}

/// NetworkManager 802.11 mode (NM80211Mode).
pub mod nm_80211_mode {
    pub const INFRA: u32 = 2;
}

/// NetworkManager access point flags (NM80211ApFlags).
pub mod nm_80211_ap_flags {
    pub const PRIVACY: u32 = 0x1;
}

/// NetworkManager access point security flags (NM80211ApSecurityFlags).
pub mod nm_80211_ap_sec {
    pub const PAIR_TKIP: u32 = 0x4;
    pub const PAIR_CCMP: u32 = 0x8;
    pub const GROUP_WEP40: u32 = 0x10;
    pub const GROUP_WEP104: u32 = 0x20;
    pub const GROUP_TKIP: u32 = 0x40;
    pub const GROUP_CCMP: u32 = 0x80;
    pub const KEY_MGMT_PSK: u32 = 0x100;
    pub const KEY_MGMT_802_1X: u32 = 0x200;
    pub const KEY_MGMT_SAE: u32 = 0x400;
    pub const KEY_MGMT_OWE: u32 = 0x800;
    pub const KEY_MGMT_EAP_SUITE_B_192: u32 = 0x2000;
}

/// `802-11-wireless-security.key-mgmt` for an AP's security, None if open.
/// "none" is WEP (privacy without RSN).
pub fn key_mgmt(privacy: bool, rsn_flags: u32) -> Option<&'static str> {
    use nm_80211_ap_sec::*;
    [
        (KEY_MGMT_EAP_SUITE_B_192, "wpa-eap-suite-b-192"),
        (KEY_MGMT_802_1X, "wpa-eap"),
        (KEY_MGMT_SAE, "sae"),
        (KEY_MGMT_PSK, "wpa-psk"),
        (KEY_MGMT_OWE, "owe"),
    ]
    .into_iter()
    .find(|(flag, _)| rsn_flags & flag != 0)
    .map(|(_, key_mgmt)| key_mgmt)
    .or(privacy.then_some("none"))
}

/// NetworkManager connectivity state (NMConnectivityState).
pub mod nm_connectivity {
    pub const UNKNOWN: u32 = 0;
    pub const NONE: u32 = 1;
    pub const PORTAL: u32 = 2;
    pub const LIMITED: u32 = 3;
    pub const FULL: u32 = 4;
}

/// NetworkManager device state reason (NMDeviceStateReason).
pub mod nm_device_state_reason {
    pub const NONE: u32 = 0;
    pub const USER_REQUESTED: u32 = 39;
}

/// NetworkManager active connection state (NMActiveConnectionState).
pub mod nm_active_connection_state {
    pub const UNKNOWN: u32 = 0;
    pub const ACTIVATED: u32 = 2;
    pub const DEACTIVATED: u32 = 4;
}

/// NetworkManager active connection state reason (NMActiveConnectionStateReason).
pub mod nm_active_connection_state_reason {
    pub const UNKNOWN: u32 = 0;
    pub const USER_DISCONNECTED: u32 = 2;
}

/// Linux netlink interface flags.
pub mod netlink_flags {
    pub const IFF_UP: u32 = 0x1;
    pub const IFF_RUNNING: u32 = 0x40;
    pub const IFF_LOWER_UP: u32 = 0x10000;
    pub const IFF_DORMANT: u32 = 0x20000;
}

/// Connectivity tier from routes alone, before factoring in the HTTP probe result.
pub enum RouteTier {
    Disconnected,
    Local,
    HasGateway,
}

/// Deduce the route-based connectivity tier from device states and routes.
pub fn deduce_route_tier(
    devices: &std::collections::HashMap<i32, crate::state::DeviceInfo>,
) -> RouteTier {
    let mut has_local = false;

    for dev in devices.values() {
        let has_ip = !dev.ipv4_addrs.is_empty() || !dev.ipv6_addrs.is_empty();
        if has_ip {
            has_local = true;
            if dev.has_gateway() {
                return RouteTier::HasGateway;
            }
        }
    }

    if has_local {
        RouteTier::Local
    } else {
        RouteTier::Disconnected
    }
}

/// Whether an `NMState` means a gateway is present (`SITE` or `GLOBAL`).
pub fn state_has_gateway(global_state: u32) -> bool {
    global_state == nm_state::CONNECTED_SITE || global_state == nm_state::CONNECTED_GLOBAL
}

/// `SITE` if the probe hasn't confirmed full connectivity yet, `GLOBAL` otherwise.
pub fn gateway_state_for_connectivity(connectivity: u32) -> u32 {
    if connectivity == nm_connectivity::FULL {
        nm_state::CONNECTED_GLOBAL
    } else {
        nm_state::CONNECTED_SITE
    }
}

/// Outcome of an HTTP connectivity probe against the configured check URI.
pub enum ProbeResult {
    Full,
    Portal,
    Failed,
}

/// Map an HTTP connectivity probe outcome to `NMConnectivityState`.
pub fn probe_result_to_connectivity(result: ProbeResult) -> u32 {
    match result {
        ProbeResult::Full => nm_connectivity::FULL,
        ProbeResult::Portal => nm_connectivity::PORTAL,
        ProbeResult::Failed => nm_connectivity::LIMITED,
    }
}

/// Convert a scan-result signal level in dBm to a 0–100 quality, like NM's
/// `nm_wifi_utils_level_to_quality()`: linear between -100 dBm (0%) and
/// -40 dBm (100%). 0 dBm means "unknown" and maps to 0.
pub fn scan_dbm_to_strength(dbm: i32) -> u8 {
    if dbm >= 0 {
        return 0;
    }
    ((dbm.clamp(-100, -40) + 100) * 100 / 60) as u8
}

/// Convert the live station signal in dBm to a 0–100 quality, like NM's
/// `nl80211_xbm_to_percent()`: linear between -90 dBm (30%) and -20 dBm (100%),
/// i.e. `dBm + 120`.
pub fn station_dbm_to_strength(dbm: i32) -> u8 {
    (dbm.clamp(-90, -20) + 120) as u8
}

/// Map device type to NM connection type string.
pub fn device_type_to_connection_type(device_type: u32) -> &'static str {
    match device_type {
        nm_device_type::WIREGUARD => "wireguard",
        nm_device_type::WIFI => "802-11-wireless",
        _ => "802-3-ethernet",
    }
}

/// Map netlink link flags to NM device state.
pub fn netlink_flags_to_nm_device(flags: u32, has_ipv4: bool, has_ipv6: bool) -> u32 {
    use netlink_flags::*;

    let is_up = (flags & IFF_UP) != 0;
    let is_running = (flags & IFF_RUNNING) != 0;
    let is_lower_up = (flags & IFF_LOWER_UP) != 0;
    let is_dormant = (flags & IFF_DORMANT) != 0;

    if !is_up {
        return nm_device_state::DISCONNECTED;
    }

    if is_dormant {
        return nm_device_state::UNAVAILABLE;
    }

    let has_carrier = is_running || is_lower_up;
    let has_ip = has_ipv4 || has_ipv6;

    match (has_carrier, has_ip) {
        (false, _) => nm_device_state::UNAVAILABLE,
        (true, false) => nm_device_state::IP_CONFIG,
        (true, true) => nm_device_state::ACTIVATED,
    }
}
