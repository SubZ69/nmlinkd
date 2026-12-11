use std::collections::HashMap;
use std::sync::atomic::{AtomicI64, Ordering};

use tracing::warn;
use zbus::Connection;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::mapping::{nm_80211_ap_flags, nm_80211_mode, nm_device_state};
use crate::nm::signals;
use crate::state::{self, SharedState, SharedStateExt, WifiInfo};

pub struct NmDevice {
    pub ifindex: i32,
    pub state: SharedState,
}

pub struct NmDeviceWired {
    pub ifindex: i32,
    pub state: SharedState,
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.Device.Wired")]
impl NmDeviceWired {
    #[zbus(property)]
    async fn hw_address(&self) -> String {
        self.state
            .with_device(self.ifindex, |d| d.hw_address.clone())
            .await
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn perm_hw_address(&self) -> String {
        self.hw_address().await
    }

    #[zbus(property)]
    async fn speed(&self) -> u32 {
        self.state
            .with_device(self.ifindex, |d| d.speed())
            .await
            .unwrap_or(0)
    }

    #[zbus(property)]
    async fn carrier(&self) -> bool {
        self.state
            .with_device(self.ifindex, |d| d.carrier())
            .await
            .unwrap_or(false)
    }
}

pub struct NmDeviceWireless {
    ifindex: i32,
    state: SharedState,
    /// CLOCK_BOOTTIME ms of the last RequestScan, -1 if none.
    last_scan: AtomicI64,
}

impl NmDeviceWireless {
    pub fn new(ifindex: i32, state: SharedState) -> Self {
        Self {
            ifindex,
            state,
            last_scan: AtomicI64::new(-1),
        }
    }
}

/// Read-only Wi-Fi interface: nmlinkd mirrors the kernel and never scans or
/// changes the radio state (that belongs to iwd/wpa_supplicant).
#[zbus::interface(name = "org.freedesktop.NetworkManager.Device.Wireless")]
impl NmDeviceWireless {
    #[zbus(property)]
    async fn hw_address(&self) -> String {
        self.state
            .with_device(self.ifindex, |d| d.hw_address.clone())
            .await
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn perm_hw_address(&self) -> String {
        self.hw_address().await
    }

    #[zbus(property)]
    fn mode(&self) -> u32 {
        nm_80211_mode::INFRA
    }

    #[zbus(property)]
    async fn bitrate(&self) -> u32 {
        self.state
            .with_device(self.ifindex, |d| d.wifi.as_ref().map_or(0, |w| w.bitrate))
            .await
            .unwrap_or(0)
    }

    #[zbus(property)]
    async fn active_access_point(&self) -> OwnedObjectPath {
        self.associated_ap().await.unwrap_or_else(state::root_path)
    }

    #[zbus(property)]
    async fn access_points(&self) -> Vec<OwnedObjectPath> {
        self.associated_ap().await.into_iter().collect()
    }

    #[zbus(property)]
    fn wireless_capabilities(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn last_scan(&self) -> i64 {
        self.last_scan.load(Ordering::Relaxed)
    }

    async fn get_access_points(&self) -> Vec<OwnedObjectPath> {
        self.access_points().await
    }

    async fn get_all_access_points(&self) -> Vec<OwnedObjectPath> {
        self.access_points().await
    }

    /// Never scans: that is the Wi-Fi daemon's job. But clients wait for
    /// `LastScan` to change to consider the scan finished (GNOME Shell polls
    /// it forever, spinner included), so bump it to "now" and notify.
    async fn request_scan(
        &self,
        _options: HashMap<String, OwnedValue>,
        #[zbus(signal_emitter)] emitter: SignalEmitter<'_>,
    ) {
        if let Some(now) = boottime_ms() {
            self.last_scan.store(now, Ordering::Relaxed);
            if let Err(e) = self.last_scan_changed(&emitter).await {
                warn!(ifindex = self.ifindex, "failed to emit LastScan change: {e}");
            }
        }
    }

    /// networkmanager-qt (Plasma) tracks access points through these two
    /// signals only, ignoring the `AccessPoints` property.
    #[zbus(signal)]
    pub async fn access_point_added(
        emitter: &SignalEmitter<'_>,
        access_point: OwnedObjectPath,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    pub async fn access_point_removed(
        emitter: &SignalEmitter<'_>,
        access_point: OwnedObjectPath,
    ) -> zbus::Result<()>;
}

impl NmDeviceWireless {
    async fn associated_ap(&self) -> Option<OwnedObjectPath> {
        self.state
            .with_device(self.ifindex, |d| d.associated_ap())
            .await
            .flatten()
    }
}

/// Milliseconds since boot, suspend included (CLOCK_BOOTTIME, as NM uses for
/// `LastScan`), read from /proc/uptime.
fn boottime_ms() -> Option<i64> {
    let uptime = std::fs::read_to_string("/proc/uptime").ok()?;
    let secs: f64 = uptime.split_whitespace().next()?.parse().ok()?;
    Some((secs * 1000.0) as i64)
}

/// The BSS a Wi-Fi device is associated with. Always registered alongside its
/// device; only referenced by `ActiveAccessPoint` while associated.
pub fn ap_flags(wifi: &WifiInfo) -> u32 {
    if wifi.privacy { nm_80211_ap_flags::PRIVACY } else { 0 }
}

pub struct NmAccessPoint {
    pub ifindex: i32,
    pub state: SharedState,
}

impl NmAccessPoint {
    async fn with_wifi<T: Default>(&self, f: impl FnOnce(&WifiInfo) -> T) -> T {
        self.state
            .with_device(self.ifindex, |d| d.wifi.as_ref().map(f))
            .await
            .flatten()
            .unwrap_or_default()
    }
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.AccessPoint")]
impl NmAccessPoint {
    #[zbus(property)]
    async fn ssid(&self) -> Vec<u8> {
        self.with_wifi(|w| w.ssid.clone()).await
    }

    #[zbus(property)]
    async fn strength(&self) -> u8 {
        self.with_wifi(|w| w.strength).await
    }

    #[zbus(property)]
    async fn frequency(&self) -> u32 {
        self.with_wifi(|w| w.frequency).await
    }

    #[zbus(property)]
    async fn hw_address(&self) -> String {
        self.with_wifi(|w| w.bssid.clone()).await
    }

    #[zbus(property)]
    fn mode(&self) -> u32 {
        nm_80211_mode::INFRA
    }

    #[zbus(property)]
    fn max_bitrate(&self) -> u32 {
        0
    }

    #[zbus(property)]
    async fn flags(&self) -> u32 {
        self.with_wifi(ap_flags).await
    }

    /// WPA1 (vendor IE) isn't parsed.
    #[zbus(property)]
    fn wpa_flags(&self) -> u32 {
        0
    }

    #[zbus(property)]
    async fn rsn_flags(&self) -> u32 {
        self.with_wifi(|w| w.rsn_flags).await
    }

    #[zbus(property)]
    fn last_seen(&self) -> i32 {
        -1
    }
}

/// Stub interface — gnome-control-center requires it for NM_IS_DEVICE_WIREGUARD().
/// Properties left empty: not useful for a read-only bridge.
pub struct NmDeviceWireGuard;

#[zbus::interface(name = "org.freedesktop.NetworkManager.Device.WireGuard")]
impl NmDeviceWireGuard {
    #[zbus(property)]
    fn public_key(&self) -> Vec<u8> {
        Vec::new()
    }

    #[zbus(property)]
    fn listen_port(&self) -> u16 {
        0
    }

    #[zbus(property)]
    fn fw_mark(&self) -> u32 {
        0
    }
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.Device")]
impl NmDevice {
    #[zbus(property(emits_changed_signal = "false"))]
    async fn state(&self) -> u32 {
        self.state
            .with_device(self.ifindex, |d| d.nm_state)
            .await
            .unwrap_or(0)
    }

    #[zbus(property)]
    async fn state_reason(&self) -> (u32, u32) {
        let nm_state = self.state().await;
        (nm_state, 0) // reason 0 = NM_DEVICE_STATE_REASON_NONE
    }

    #[zbus(property)]
    async fn hw_address(&self) -> String {
        self.state
            .with_device(self.ifindex, |d| d.hw_address.clone())
            .await
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn interface(&self) -> String {
        self.state
            .with_device(self.ifindex, |d| d.name.clone())
            .await
            .unwrap_or_default()
    }

    #[zbus(property)]
    async fn ip_interface(&self) -> String {
        self.interface().await
    }

    #[zbus(property)]
    async fn device_type(&self) -> u32 {
        self.state
            .with_device(self.ifindex, |d| d.device_type)
            .await
            .expect("device exists for active D-Bus path")
    }

    #[zbus(property)]
    async fn managed(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn real(&self) -> bool {
        true
    }

    #[zbus(property)]
    async fn autoconnect(&self) -> bool {
        true
    }

    #[zbus(property)]
    fn available_connections(&self) -> Vec<OwnedObjectPath> {
        vec![state::settings_path(self.ifindex)]
    }

    #[zbus(property)]
    async fn active_connection(&self) -> OwnedObjectPath {
        let is_activated = self
            .state
            .with_device(self.ifindex, |d| d.nm_state >= nm_device_state::ACTIVATED)
            .await
            .unwrap_or(false);
        if is_activated {
            state::active_connection_path(self.ifindex)
        } else {
            state::root_path()
        }
    }

    #[zbus(property)]
    async fn ip4_config(&self) -> OwnedObjectPath {
        state::ip4_config_path(self.ifindex)
    }

    #[zbus(property)]
    async fn ip6_config(&self) -> OwnedObjectPath {
        state::ip6_config_path(self.ifindex)
    }

    async fn disconnect(
        &self,
        #[zbus(connection)] nm_conn: &Connection,
    ) -> zbus::fdo::Result<()> {
        signals::start_user_deactivation(nm_conn, &self.state, self.ifindex).await
    }

    #[zbus(signal)]
    pub async fn state_changed(
        emitter: &SignalEmitter<'_>,
        new_state: u32,
        old_state: u32,
        reason: u32,
    ) -> zbus::Result<()>;
}
