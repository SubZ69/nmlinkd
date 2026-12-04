//! Read-only Wi-Fi information via nl80211.
//!
//! Only reads kernel state: the cached BSS table (`NL80211_CMD_GET_SCAN` dump)
//! for SSID/BSSID/frequency, and the station entry (`NL80211_CMD_GET_STATION`)
//! for live signal and bitrate, like NM's periodic update. Never triggers a
//! scan or changes anything: that belongs to the Wi-Fi daemon (iwd,
//! wpa_supplicant).

use futures::TryStreamExt;
use tracing::{debug, warn};
use wl_nl80211::{
    Nl80211Attr, Nl80211BssInfo, Nl80211Error, Nl80211Handle, Nl80211RateInfo, Nl80211StationInfo,
};

use super::queries::format_mac;
use crate::mapping;
use crate::state::WifiInfo;

const NL80211_BSS_STATUS_ASSOCIATED: u32 = 1;
/// Information element ID for the SSID.
const IE_SSID: u8 = 0;

/// Query the BSS the interface is associated with: `Some(None)` when not
/// associated, `None` when the query failed (the caller keeps what it had,
/// a transient error must not look like a disassociation).
pub async fn query_wifi_info(ifindex: u32) -> Option<Option<WifiInfo>> {
    let (conn, handle, _) = wl_nl80211::new_connection()
        .map_err(|e| warn!("nl80211: connection failed: {e}"))
        .ok()?;
    let conn_task = tokio::spawn(conn);

    let info = query(&handle, ifindex)
        .await
        .map_err(|e| warn!(ifindex, "nl80211: BSS dump failed: {e}"))
        .ok();
    conn_task.abort();

    debug!(ifindex, ?info, "nl80211: associated BSS");
    info
}

async fn query(handle: &Nl80211Handle, ifindex: u32) -> Result<Option<WifiInfo>, Nl80211Error> {
    // Station first: the BSS dump below stops early, leaving its stream undrained.
    // Not fatal: without it, signal and bitrate fall back to the scan values.
    let station = station_info(handle, ifindex).await.unwrap_or_else(|e| {
        debug!(ifindex, "nl80211: station dump failed: {e}");
        None
    });
    let mut info = associated_bss(handle, ifindex).await?;
    if let (Some(info), Some(station)) = (&mut info, station) {
        apply_station_info(&station, info);
    }
    Ok(info)
}

/// The station entry of the AP we're associated with.
async fn station_info(
    handle: &Nl80211Handle,
    ifindex: u32,
) -> Result<Option<Vec<Nl80211StationInfo>>, Nl80211Error> {
    let mut station = None;
    let mut dump = handle.station().dump(ifindex).execute().await;
    while let Some(msg) = dump.try_next().await? {
        for attr in msg.payload.attributes {
            if let Nl80211Attr::StationInfo(info) = attr
                && station.is_none()
            {
                station = Some(info);
            }
        }
    }
    Ok(station)
}

async fn associated_bss(
    handle: &Nl80211Handle,
    ifindex: u32,
) -> Result<Option<WifiInfo>, Nl80211Error> {
    let mut dump = handle.scan().dump(ifindex).execute().await;
    while let Some(msg) = dump.try_next().await? {
        for attr in msg.payload.attributes {
            if let Nl80211Attr::Bss(bss) = attr
                && bss.contains(&Nl80211BssInfo::Status(NL80211_BSS_STATUS_ASSOCIATED))
            {
                return Ok(Some(wifi_info_from_bss(&bss)));
            }
        }
    }
    Ok(None)
}

fn wifi_info_from_bss(bss: &[Nl80211BssInfo]) -> WifiInfo {
    let mut info = WifiInfo::default();
    for attr in bss {
        match attr {
            Nl80211BssInfo::Bssid(mac) => info.bssid = format_mac(mac),
            Nl80211BssInfo::Frequency(mhz) => info.frequency = *mhz,
            // mBm = 1/100 dBm. Only refreshed by scans: overridden by the
            // station's live signal when available.
            Nl80211BssInfo::SignalMbm(mbm) => {
                info.strength = mapping::scan_dbm_to_strength(mbm / 100);
            }
            Nl80211BssInfo::RawInformationElements(ies) => {
                info.ssid = ssid_from_ies(ies).unwrap_or_default();
            }
            _ => {}
        }
    }
    info
}

/// Live signal and TX bitrate, as NM's `wifi_nl80211_get_station()` reads them.
fn apply_station_info(station: &[Nl80211StationInfo], info: &mut WifiInfo) {
    let mut signal = None;
    let mut beacon_signal = None;
    for attr in station {
        match attr {
            Nl80211StationInfo::Signal(dbm) => signal = Some(*dbm),
            Nl80211StationInfo::BeaconSignalAvg(dbm) => beacon_signal = Some(*dbm),
            Nl80211StationInfo::TxBitrate(rate) => info.bitrate = bitrate_kbps(rate),
            _ => {}
        }
    }
    if let Some(dbm) = signal.or(beacon_signal) {
        info.strength = mapping::station_dbm_to_strength(dbm.into());
    }
}

/// Both bitrate attributes are in 100 kbit/s; the 32-bit one supersedes the
/// 16-bit one, which overflows on fast links.
fn bitrate_kbps(rate: &[Nl80211RateInfo]) -> u32 {
    let mut bitrate = 0;
    for attr in rate {
        match attr {
            Nl80211RateInfo::Bitrate32(v) => return v * 100,
            Nl80211RateInfo::Bitrate(v) => bitrate = u32::from(*v) * 100,
            _ => {}
        }
    }
    bitrate
}

/// Extract the raw SSID from 802.11 information elements.
///
/// SSIDs are arbitrary bytes (not necessarily UTF-8), as NM's `ay` expects.
/// Hand-rolled rather than `Ieee80211Elements::parse()`, which fails entirely
/// if any other IE is malformed (vendors do ship malformed IEs).
fn ssid_from_ies(ies: &[u8]) -> Option<Vec<u8>> {
    let mut off = 0;
    while off + 2 <= ies.len() {
        let ie_type = ies[off];
        let ie_len = ies[off + 1] as usize;
        let data = ies.get(off + 2..off + 2 + ie_len)?;
        if ie_type == IE_SSID {
            return (!data.is_empty()).then(|| data.to_vec());
        }
        off += 2 + ie_len;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_ies_are_rejected() {
        assert_eq!(ssid_from_ies(&[0, 10, b'a']), None);
    }
}
