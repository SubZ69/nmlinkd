//! Wi-Fi radio state from rfkill: read from sysfs, written through
//! `/dev/rfkill` only when a client sets `WirelessEnabled` (GNOME's Wi-Fi
//! toggle), like NM does.

use std::fs;
use std::io::Write;
use std::path::Path;

const RFKILL_CLASS: &str = "/sys/class/rfkill";
const RFKILL_DEV: &str = "/dev/rfkill";
/// `RFKILL_TYPE_WLAN` from linux/rfkill.h.
const RFKILL_TYPE_WLAN: u8 = 1;
/// `RFKILL_OP_CHANGE_ALL` from linux/rfkill.h.
const RFKILL_OP_CHANGE_ALL: u8 = 3;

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

/// Soft-block or unblock every Wi-Fi radio, like NM's `_rfkill_update_system()`.
/// The Wi-Fi daemon reacts to rfkill itself (powers down, reconnects on unblock).
pub fn set_wlan_enabled(enabled: bool) -> std::io::Result<()> {
    // struct rfkill_event (v1, 8 bytes): idx (ignored by CHANGE_ALL), type, op, soft, hard.
    let mut event = [0u8; 8];
    event[4] = RFKILL_TYPE_WLAN;
    event[5] = RFKILL_OP_CHANGE_ALL;
    event[6] = u8::from(!enabled);
    fs::OpenOptions::new()
        .write(true)
        .open(RFKILL_DEV)?
        .write_all(&event)
}

fn read_attr(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|s| s.trim().to_string())
}
