//! Read-only view of the Wi-Fi radio state from rfkill (sysfs).
//!
//! nmlinkd never blocks/unblocks the radio: that is left to `rfkill` or the
//! Wi-Fi daemon. We only mirror the current state on the NM Manager.

use std::fs;
use std::path::Path;

const RFKILL_CLASS: &str = "/sys/class/rfkill";

/// Wi-Fi radio state aggregated over all `wlan` rfkill switches.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WlanRadio {
    /// No switch is soft-blocked (maps to `WirelessEnabled`).
    pub enabled: bool,
    /// No switch is hard-blocked (maps to `WirelessHardwareEnabled`).
    pub hw_enabled: bool,
}

impl Default for WlanRadio {
    fn default() -> Self {
        Self {
            enabled: true,
            hw_enabled: true,
        }
    }
}

/// Read the current Wi-Fi radio state. Without any `wlan` switch, the radio
/// is reported as enabled.
pub fn wlan_radio() -> WlanRadio {
    let mut radio = WlanRadio::default();

    let Ok(entries) = fs::read_dir(RFKILL_CLASS) else {
        return radio;
    };

    for entry in entries.flatten() {
        let dir = entry.path();
        if read_attr(&dir, "type").as_deref() != Some("wlan") {
            continue;
        }
        if read_attr(&dir, "soft").as_deref() == Some("1") {
            radio.enabled = false;
        }
        if read_attr(&dir, "hard").as_deref() == Some("1") {
            radio.hw_enabled = false;
        }
    }

    radio
}

fn read_attr(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|s| s.trim().to_string())
}
