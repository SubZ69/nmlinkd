use std::collections::HashMap;
use zbus::object_server::SignalEmitter;
use zbus::zvariant::Value;

use crate::mapping::{self, nm_device_type};
use crate::state::{self, SharedState, SharedStateExt};

pub struct NmSettingsConnection {
    pub ifindex: i32,
    pub state: SharedState,
}

#[zbus::interface(name = "org.freedesktop.NetworkManager.Settings.Connection")]
impl NmSettingsConnection {
    async fn get_settings(&self) -> HashMap<String, HashMap<String, Value<'_>>> {
        let mut settings = HashMap::new();
        let mut connection = HashMap::new();
        let (iface_name, device_type, ssid, key_mgmt) = self
            .state
            .with_device(self.ifindex, |d| {
                (d.name.clone(), d.device_type, d.last_ssid.clone(), d.last_key_mgmt)
            })
            .await
            .expect("device exists for active D-Bus path");

        let conn_type = mapping::device_type_to_connection_type(device_type);

        let uuid = state::connection_uuid(&iface_name);
        connection.insert("id".to_string(), Value::new(iface_name.clone()));
        connection.insert("uuid".to_string(), Value::new(uuid));
        connection.insert("type".to_string(), Value::new(conn_type));
        connection.insert("interface-name".to_string(), Value::new(iface_name));

        settings.insert("connection".to_string(), connection);

        // Type-specific section — required for libnm's
        // nm_device_filter_connections() to consider this connection
        // compatible with the device.
        match device_type {
            nm_device_type::WIREGUARD => {}
            nm_device_type::WIFI => {
                // The ssid key must be present: a missing one yields a NULL
                // GBytes in libnm and crashes gnome-control-center.
                let mut wireless = HashMap::new();
                wireless.insert("ssid".to_string(), Value::new(ssid));
                wireless.insert("mode".to_string(), Value::new("infrastructure"));
                settings.insert("802-11-wireless".to_string(), wireless);
                // Plasma shows the security type (and padlock) from this section.
                if let Some(key_mgmt) = key_mgmt {
                    let security = HashMap::from([("key-mgmt".to_string(), Value::new(key_mgmt))]);
                    settings.insert("802-11-wireless-security".to_string(), security);
                }
            }
            _ => {
                settings.insert("802-3-ethernet".to_string(), HashMap::new());
            }
        }

        settings
    }

    #[zbus(property)]
    fn unsaved(&self) -> bool {
        false
    }

    #[zbus(property)]
    fn flags(&self) -> u32 {
        0 // NM_SETTINGS_CONNECTION_FLAG_NONE
    }

    #[zbus(property)]
    fn filename(&self) -> String {
        String::new()
    }

    /// Settings changed: libnm caches GetSettings and only calls it again on this.
    #[zbus(signal)]
    pub async fn updated(emitter: &SignalEmitter<'_>) -> zbus::Result<()>;
}
