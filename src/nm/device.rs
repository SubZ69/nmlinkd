use std::collections::HashMap;
use zbus::Connection;
use zbus::object_server::SignalEmitter;

use zbus::zvariant::{OwnedObjectPath, OwnedValue};

use crate::mapping::{nm_80211_mode, nm_device_state};
use crate::nm::signals;
use crate::state::{self, SharedState, SharedStateExt};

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
    pub ifindex: i32,
    pub state: SharedState,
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
    fn bitrate(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn active_access_point(&self) -> OwnedObjectPath {
        OwnedObjectPath::try_from("/").expect("valid root path")
    }

    #[zbus(property)]
    fn access_points(&self) -> Vec<OwnedObjectPath> {
        Vec::new()
    }

    #[zbus(property)]
    fn wireless_capabilities(&self) -> u32 {
        0
    }

    #[zbus(property)]
    fn last_scan(&self) -> i64 {
        -1
    }

    fn get_access_points(&self) -> Vec<OwnedObjectPath> {
        self.access_points()
    }

    fn get_all_access_points(&self) -> Vec<OwnedObjectPath> {
        self.access_points()
    }

    /// No-op: scanning is the Wi-Fi daemon's job. Returns success so libnm
    /// (which calls this when the network menu opens) doesn't log errors.
    fn request_scan(&self, _options: HashMap<String, OwnedValue>) {}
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
