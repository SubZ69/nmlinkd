//! Wi-Fi radio state from rfkill: read from sysfs, written through
//! `/dev/rfkill` only when a client sets `WirelessEnabled` (GNOME's Wi-Fi
//! toggle), much like NM does.

use std::fs;
use std::io::Write;
use std::path::Path;

const RFKILL_CLASS: &str = "/sys/class/rfkill";
const RFKILL_DEV: &str = "/dev/rfkill";
/// `RFKILL_TYPE_WLAN` from linux/rfkill.h.
const RFKILL_TYPE_WLAN: u8 = 1;
/// `RFKILL_OP_CHANGE` / `RFKILL_OP_CHANGE_ALL` from linux/rfkill.h.
const RFKILL_OP_CHANGE: u8 = 2;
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

/// Turn the Wi-Fi radio on or off through rfkill. The Wi-Fi daemon reacts to
/// rfkill itself (powers down, reconnects on unblock).
///
/// Enabling unblocks every Wi-Fi switch, like NM's `_rfkill_update_system()`
/// (CHANGE_ALL), so a radio blocked elsewhere (e.g. an Fn key) comes back too.
/// Disabling only blocks the cards' own switches (`phyN`): platform switches
/// (e.g. `dell-wifi`) can cut the card's power, which then shows up as
/// hard-blocked and takes long to reconnect after unblock. Falls back to
/// CHANGE_ALL if no card switch is found.
pub fn set_wlan_enabled(enabled: bool) -> std::io::Result<()> {
    let phys = if enabled { Vec::new() } else { phy_switch_indexes() };
    let soft = u8::from(!enabled);
    let events: Vec<[u8; 8]> = if phys.is_empty() {
        vec![rfkill_event(0, RFKILL_OP_CHANGE_ALL, soft)]
    } else {
        phys.into_iter()
            .map(|idx| rfkill_event(idx, RFKILL_OP_CHANGE, soft))
            .collect()
    };

    let mut dev = fs::OpenOptions::new().write(true).open(RFKILL_DEV)?;
    for event in events {
        dev.write_all(&event)?;
    }
    Ok(())
}

/// `struct rfkill_event` (v1, 8 bytes): idx (ignored by CHANGE_ALL), type, op, soft, hard.
fn rfkill_event(idx: u32, op: u8, soft: u8) -> [u8; 8] {
    let mut event = [0u8; 8];
    event[..4].copy_from_slice(&idx.to_ne_bytes());
    event[4] = RFKILL_TYPE_WLAN;
    event[5] = op;
    event[6] = soft;
    event
}

/// Indexes of the Wi-Fi switches belonging to a card (parent in the ieee80211
/// subsystem), as opposed to platform switches.
fn phy_switch_indexes() -> Vec<u32> {
    let Ok(entries) = fs::read_dir(RFKILL_CLASS) else {
        return Vec::new();
    };
    entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|dir| read_attr(dir, "type").as_deref() == Some("wlan"))
        .filter(|dir| {
            fs::canonicalize(dir.join("device/subsystem"))
                .is_ok_and(|subsystem| subsystem.ends_with("ieee80211"))
        })
        .filter_map(|dir| read_attr(&dir, "index")?.parse().ok())
        .collect()
}

fn read_attr(dir: &Path, name: &str) -> Option<String> {
    fs::read_to_string(dir.join(name))
        .ok()
        .map(|s| s.trim().to_string())
}
