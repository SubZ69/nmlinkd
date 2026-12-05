use std::collections::HashMap;

use tracing::warn;
use zbus::Connection;
use zbus::zvariant::{ObjectPath, OwnedObjectPath, Value};

use crate::mapping::{
    nm_active_connection_state, nm_active_connection_state_reason, nm_device_state,
    nm_device_state_reason, nm_device_type,
};
use crate::netlink::queries;
use crate::rfkill::WlanRadio;
use crate::state::{self, SharedState, SharedStateExt};

const NM_IFACE: &str = "org.freedesktop.NetworkManager";
const NM_DEVICE_IFACE: &str = "org.freedesktop.NetworkManager.Device";
const NM_AC_IFACE: &str = "org.freedesktop.NetworkManager.Connection.Active";
const NM_WIRELESS_IFACE: &str = "org.freedesktop.NetworkManager.Device.Wireless";
const NM_AP_IFACE: &str = "org.freedesktop.NetworkManager.AccessPoint";

/// Emit a PropertiesChanged signal with a mix of changed and invalidated properties.
async fn emit_properties_changed(
    conn: &Connection,
    path: ObjectPath<'_>,
    interface: &str,
    changed: HashMap<&str, Value<'_>>,
    invalidated: &[&str],
) {
    let Some(sender) = conn.unique_name() else {
        warn!("no unique name on connection, cannot emit PropertiesChanged");
        return;
    };
    let Ok(msg) = zbus::message::Message::signal(
        path,
        "org.freedesktop.DBus.Properties",
        "PropertiesChanged",
    )
    .and_then(|b| b.sender(sender))
    .and_then(|b| b.build(&(interface, changed, invalidated))) else {
        warn!("failed to build PropertiesChanged message");
        return;
    };

    if let Err(e) = conn.send(&msg).await {
        warn!("failed to emit PropertiesChanged: {e}");
    }
}

/// Notify D-Bus clients that the global NM state changed.
/// Emits PropertiesChanged + StateChanged signal on the Manager.
pub async fn notify_global_state_changed(
    nm_conn: &Connection,
    shared: &SharedState,
    new_global_state: u32,
) {
    let Ok(path) = ObjectPath::try_from("/org/freedesktop/NetworkManager") else {
        return;
    };

    let iface_ref = nm_conn
        .object_server()
        .interface::<_, super::manager::NmManager>(path.clone())
        .await;

    let (connectivity, active_connections, primary_connection, activating_connection) = {
        let st = shared.read().await;
        let ac: Vec<OwnedObjectPath> = st
            .devices
            .values()
            .filter(|d| d.nm_state == crate::mapping::nm_device_state::ACTIVATED)
            .map(|d| state::active_connection_path(d.ifindex))
            .collect();
        let primary: OwnedObjectPath = st
            .primary_device()
            .map(|d| state::active_connection_path(d.ifindex))
            .unwrap_or_else(state::root_path);
        let activating: OwnedObjectPath = st
            .activating_device()
            .map(|d| state::active_connection_path(d.ifindex))
            .unwrap_or_else(state::root_path);
        (st.connectivity, ac, primary, activating)
    };

    let mut changed: HashMap<&str, Value> = HashMap::new();
    changed.insert("State", Value::U32(new_global_state));
    changed.insert("Connectivity", Value::U32(connectivity));
    changed.insert("ActiveConnections", Value::from(active_connections));
    changed.insert(
        "PrimaryConnection",
        Value::ObjectPath(primary_connection.into()),
    );
    changed.insert(
        "ActivatingConnection",
        Value::ObjectPath(activating_connection.into()),
    );
    emit_properties_changed(nm_conn, path.clone(), NM_IFACE, changed, &[]).await;

    if let Ok(iface) = iface_ref
        && let Err(e) =
            super::manager::NmManager::state_changed(iface.signal_emitter(), new_global_state).await
    {
        warn!("failed to emit Manager.StateChanged: {e}");
    }
}

/// Notify D-Bus clients that a device's state changed.
/// Emits PropertiesChanged + StateChanged signals on Device and ActiveConnection.
/// Checks `user_disconnect_pending` to send reason=39 (USER_REQUESTED) when appropriate.
pub async fn notify_device_state_changed(
    nm_conn: &Connection,
    shared: &SharedState,
    ifindex: i32,
    new_state: u32,
    old_state: u32,
) {
    // Keep the flag set across DEACTIVATING; consume it once we land at or below DISCONNECTED.
    let reason = if shared
        .read()
        .await
        .user_disconnect_pending
        .contains(&ifindex)
    {
        if new_state <= nm_device_state::DISCONNECTED {
            shared
                .write()
                .await
                .user_disconnect_pending
                .remove(&ifindex);
        }
        nm_device_state_reason::USER_REQUESTED
    } else {
        nm_device_state_reason::NONE
    };

    let dev_path = state::device_path(ifindex);
    let ac_path = state::active_connection_path(ifindex);

    let active_conn_path = if new_state >= nm_device_state::ACTIVATED {
        state::active_connection_path(ifindex)
    } else {
        state::root_path()
    };

    if let Ok(path) = ObjectPath::try_from(dev_path.as_str()) {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert("State", Value::U32(new_state));
        changed.insert("StateReason", Value::from((new_state, reason)));
        changed.insert(
            "ActiveConnection",
            Value::ObjectPath(active_conn_path.into()),
        );
        emit_properties_changed(nm_conn, path, NM_DEVICE_IFACE, changed, &[]).await;
    }

    if let Ok(iface) = nm_conn
        .object_server()
        .interface::<_, super::device::NmDevice>(dev_path.as_ref())
        .await
        && let Err(e) = super::device::NmDevice::state_changed(
            iface.signal_emitter(),
            new_state,
            old_state,
            reason,
        )
        .await
    {
        warn!("failed to emit Device.StateChanged: {e}");
    }

    let ac_state = if new_state >= nm_device_state::ACTIVATED {
        nm_active_connection_state::ACTIVATED
    } else {
        nm_active_connection_state::DEACTIVATED
    };
    let old_ac_state = if old_state >= nm_device_state::ACTIVATED {
        nm_active_connection_state::ACTIVATED
    } else {
        nm_active_connection_state::DEACTIVATED
    };

    // ActiveConnection uses a different reason enum than Device
    let ac_reason = if reason == nm_device_state_reason::USER_REQUESTED {
        nm_active_connection_state_reason::USER_DISCONNECTED
    } else {
        nm_active_connection_state_reason::UNKNOWN
    };

    // Emit StateChanged signal before PropertiesChanged so that libnm has
    // the reason cached when it processes the property change notification.
    if ac_state != old_ac_state
        && let Ok(iface) = nm_conn
            .object_server()
            .interface::<_, super::active_connection::NmActiveConnection>(ac_path.as_ref())
            .await
        && let Err(e) = super::active_connection::NmActiveConnection::state_changed(
            iface.signal_emitter(),
            ac_state,
            ac_reason,
        )
        .await
    {
        warn!("failed to emit ActiveConnection.StateChanged: {e}");
    }

    if let Ok(path) = ObjectPath::try_from(ac_path.as_str()) {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert("State", Value::U32(ac_state));
        emit_properties_changed(nm_conn, path, NM_AC_IFACE, changed, &[]).await;
    }
}

/// Mark the device as user-deactivating, emit DEACTIVATING, then bring the link down.
pub async fn start_user_deactivation(
    nm_conn: &Connection,
    shared: &SharedState,
    ifindex: i32,
) -> zbus::fdo::Result<()> {
    if is_wifi(shared, ifindex).await {
        return super::manager::set_wifi_radio(false);
    }
    let (handle, transition) = {
        let mut state = shared.write().await;
        state.user_disconnect_pending.insert(ifindex);
        let handle = state.handle().clone();
        let transition = state.devices.get_mut(&ifindex).and_then(|dev| {
            let old = dev.nm_state;
            if old == nm_device_state::DEACTIVATING || old <= nm_device_state::DISCONNECTED {
                None
            } else {
                dev.nm_state = nm_device_state::DEACTIVATING;
                Some(old)
            }
        });
        (handle, transition)
    };

    if let Some(old_state) = transition {
        notify_device_state_changed(
            nm_conn,
            shared,
            ifindex,
            nm_device_state::DEACTIVATING,
            old_state,
        )
        .await;
    }

    if let Err(e) = queries::link_set_down(&handle, ifindex).await {
        warn!(ifindex, "deactivate failed: {e}");
        return Err(zbus::fdo::Error::Failed(format!(
            "Failed to deactivate: {e}"
        )));
    }
    Ok(())
}

/// Wi-Fi links belong to the Wi-Fi daemon: bringing them up/down would fight it,
/// so Connect/Disconnect on a Wi-Fi device switch the radio (rfkill) instead.
pub async fn is_wifi(shared: &SharedState, ifindex: i32) -> bool {
    shared
        .with_device(ifindex, |d| d.device_type == nm_device_type::WIFI)
        .await
        .unwrap_or(false)
}

/// Notify D-Bus clients that IP config changed on a device.
/// Emits PropertiesChanged on the Device with Ip4Config/Ip6Config paths,
/// which triggers networkmanager-qt to invalidate its cache and re-read.
pub async fn notify_device_ip_config_changed(nm_conn: &Connection, ifindex: i32) {
    let dev_path = state::device_path(ifindex);
    if let Ok(path) = ObjectPath::try_from(dev_path.as_str()) {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert(
            "Ip4Config",
            Value::ObjectPath(state::ip4_config_path(ifindex).into()),
        );
        changed.insert(
            "Ip6Config",
            Value::ObjectPath(state::ip6_config_path(ifindex).into()),
        );
        emit_properties_changed(nm_conn, path, NM_DEVICE_IFACE, changed, &[]).await;
    }
}

/// Notify D-Bus clients that a device was added (hotplug).
pub async fn notify_device_added(nm_conn: &Connection, ifindex: i32) {
    let dev_path = state::device_path(ifindex);

    let Ok(path) = ObjectPath::try_from("/org/freedesktop/NetworkManager") else {
        return;
    };
    let Ok(iface) = nm_conn
        .object_server()
        .interface::<_, super::manager::NmManager>(path)
        .await
    else {
        return;
    };
    // libnm builds its device list from the Devices property, not this signal.
    if let Err(e) = iface
        .get()
        .await
        .devices_changed(iface.signal_emitter())
        .await
    {
        warn!("failed to emit Manager.Devices change: {e}");
    }
    if let Err(e) = super::manager::NmManager::device_added(iface.signal_emitter(), dev_path).await
    {
        warn!("failed to emit Manager.DeviceAdded: {e}");
    }
}

/// Notify D-Bus clients that a device was removed (hotplug).
pub async fn notify_device_removed(nm_conn: &Connection, ifindex: i32) {
    let dev_path = state::device_path(ifindex);

    let Ok(path) = ObjectPath::try_from("/org/freedesktop/NetworkManager") else {
        return;
    };
    let Ok(iface) = nm_conn
        .object_server()
        .interface::<_, super::manager::NmManager>(path)
        .await
    else {
        return;
    };
    // libnm builds its device list from the Devices property, not this signal.
    if let Err(e) = iface
        .get()
        .await
        .devices_changed(iface.signal_emitter())
        .await
    {
        warn!("failed to emit Manager.Devices change: {e}");
    }
    if let Err(e) =
        super::manager::NmManager::device_removed(iface.signal_emitter(), dev_path).await
    {
        warn!("failed to emit Manager.DeviceRemoved: {e}");
    }
}

/// Notify D-Bus clients that the Wi-Fi radio (rfkill) state changed.
pub async fn notify_wireless_enabled_changed(nm_conn: &Connection, radio: WlanRadio) {
    let Ok(path) = ObjectPath::try_from("/org/freedesktop/NetworkManager") else {
        return;
    };
    let mut changed: HashMap<&str, Value> = HashMap::new();
    changed.insert("WirelessEnabled", Value::Bool(radio.enabled));
    changed.insert("WirelessHardwareEnabled", Value::Bool(radio.hw_enabled));
    emit_properties_changed(nm_conn, path, NM_IFACE, changed, &[]).await;
}

/// Notify that a device's connection settings changed (the Wi-Fi SSID), so
/// libnm calls GetSettings again: without it, it keeps the SSID it first saw
/// and can't match the connection to the access point.
pub async fn notify_settings_updated(nm_conn: &Connection, ifindex: i32) {
    let path = state::settings_path(ifindex);
    if let Ok(iface) = nm_conn
        .object_server()
        .interface::<_, super::settings_connection::NmSettingsConnection>(path.as_ref())
        .await
        && let Err(e) =
            super::settings_connection::NmSettingsConnection::updated(iface.signal_emitter()).await
    {
        warn!(ifindex, "failed to emit Settings.Connection.Updated: {e}");
    }
}

/// Notify D-Bus clients that a Wi-Fi device's associated BSS changed
/// (association, roaming, signal or bitrate). The AccessPoint is updated
/// before the device and active connection point to it. On an SSID change
/// ((dis)association, switch of network), the access point is also removed
/// then added back, for clients that only follow those signals (Plasma).
pub async fn notify_wifi_changed(
    nm_conn: &Connection,
    shared: &SharedState,
    ifindex: i32,
    ap_changed: bool,
) {
    let Some((wifi, ap)) = shared
        .with_device(ifindex, |d| (d.wifi.clone(), d.associated_ap()))
        .await
    else {
        return;
    };

    let wireless = nm_conn
        .object_server()
        .interface::<_, super::device::NmDeviceWireless>(state::device_path(ifindex))
        .await
        .ok();
    if ap_changed
        && let Some(iface) = &wireless
        && let Err(e) = super::device::NmDeviceWireless::access_point_removed(
            iface.signal_emitter(),
            state::access_point_path(ifindex),
        )
        .await
    {
        warn!(ifindex, "failed to emit AccessPointRemoved: {e}");
    }

    if let (Some(w), Some(ap_path)) = (&wifi, &ap)
        && let Ok(path) = ObjectPath::try_from(ap_path.as_str())
    {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert("Ssid", Value::from(w.ssid.clone()));
        changed.insert("Strength", Value::U8(w.strength));
        changed.insert("Frequency", Value::U32(w.frequency));
        changed.insert("HwAddress", Value::from(w.bssid.clone()));
        emit_properties_changed(nm_conn, path, NM_AP_IFACE, changed, &[]).await;
    }

    if ap_changed
        && let (Some(iface), Some(ap_path)) = (&wireless, &ap)
        && let Err(e) = super::device::NmDeviceWireless::access_point_added(
            iface.signal_emitter(),
            ap_path.clone(),
        )
        .await
    {
        warn!(ifindex, "failed to emit AccessPointAdded: {e}");
    }

    let active_ap = ap.clone().unwrap_or_else(state::root_path);
    let aps: Vec<OwnedObjectPath> = ap.into_iter().collect();
    let dev_path = state::device_path(ifindex);
    if let Ok(path) = ObjectPath::try_from(dev_path.as_str()) {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert(
            "ActiveAccessPoint",
            Value::ObjectPath(active_ap.clone().into()),
        );
        changed.insert("AccessPoints", Value::from(aps));
        changed.insert(
            "Bitrate",
            Value::U32(wifi.as_ref().map_or(0, |w| w.bitrate)),
        );
        emit_properties_changed(nm_conn, path, NM_WIRELESS_IFACE, changed, &[]).await;
    }

    let ac_path = state::active_connection_path(ifindex);
    if let Ok(path) = ObjectPath::try_from(ac_path.as_str()) {
        let mut changed: HashMap<&str, Value> = HashMap::new();
        changed.insert("SpecificObject", Value::ObjectPath(active_ap.into()));
        emit_properties_changed(nm_conn, path, NM_AC_IFACE, changed, &[]).await;
    }
}
