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
    Ieee80211AkmSuite as Akm, Ieee80211CapabilityInfo, Ieee80211CipherSuite as Cipher,
    Ieee80211ElementRsn, Nl80211Attr, Nl80211BssInfo, Nl80211Error, Nl80211Handle,
    Nl80211RateInfo, Nl80211StationInfo,
};

use super::queries::format_mac;
use crate::mapping;
use crate::state::WifiInfo;

const NL80211_BSS_STATUS_ASSOCIATED: u32 = 1;
/// Information element IDs.
const IE_SSID: u8 = 0;
const IE_RSN: u8 = 48;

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
            Nl80211BssInfo::Capability(cap) => {
                info.privacy = cap.contains(Ieee80211CapabilityInfo::Privacy);
            }
            Nl80211BssInfo::RawInformationElements(ies) => {
                info.ssid = find_ie(ies, IE_SSID).unwrap_or_default().to_vec();
                info.rsn_flags = find_ie(ies, IE_RSN)
                    .and_then(|body| Ieee80211ElementRsn::parse(body).ok())
                    .map_or(0, |rsn| rsn_flags(&rsn));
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

/// Body of the first information element with this ID.
///
/// Hand-rolled rather than `Ieee80211Elements::parse()`, which fails entirely
/// if any other IE is malformed (vendors do ship malformed IEs).
fn find_ie(ies: &[u8], id: u8) -> Option<&[u8]> {
    let mut off = 0;
    while off + 2 <= ies.len() {
        let ie_len = ies[off + 1] as usize;
        let data = ies.get(off + 2..off + 2 + ie_len)?;
        if ies[off] == id {
            return Some(data);
        }
        off += 2 + ie_len;
    }
    None
}

/// NM80211ApSecurityFlags for an RSN element, with wpa_supplicant's AKM grouping.
fn rsn_flags(rsn: &Ieee80211ElementRsn) -> u32 {
    use mapping::nm_80211_ap_sec::*;
    let akm = rsn.akm_suits.iter().map(|akm| match akm {
        Akm::Psk | Akm::PskSha256 | Akm::FtPsk => KEY_MGMT_PSK,
        Akm::Ieee8021x
        | Akm::Ieee8021xSha256
        | Akm::FtIeee8021x
        | Akm::FilsSha256AesSiv256OrIeee8021x
        | Akm::FilsSha384AesSiv512OrIeee8021x
        | Akm::FtFilsSha256AesSiv256OrIeee8021x
        | Akm::FtFilsSha384AesSiv512OrIeee8021x => KEY_MGMT_802_1X,
        Akm::Sae | Akm::FtSae => KEY_MGMT_SAE,
        Akm::Owe => KEY_MGMT_OWE,
        Akm::Ieee8021xCnsa | Akm::FtIeee8021xSha384SuiteB => KEY_MGMT_EAP_SUITE_B_192,
        _ => 0,
    });
    let pairwise = rsn.pairwise_ciphers.iter().map(|cipher| match cipher {
        Cipher::Tkip => PAIR_TKIP,
        Cipher::Ccmp128 => PAIR_CCMP,
        _ => 0,
    });
    let group = match rsn.group_cipher {
        Some(Cipher::Wep40) => GROUP_WEP40,
        Some(Cipher::Wep104) => GROUP_WEP104,
        Some(Cipher::Tkip) => GROUP_TKIP,
        Some(Cipher::Ccmp128) => GROUP_CCMP,
        _ => 0,
    };
    akm.chain(pairwise).fold(group, |flags, flag| flags | flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_ies_are_rejected() {
        assert_eq!(find_ie(&[0, 10, b'a'], IE_SSID), None);
    }

    #[test]
    fn wpa2_wpa3_transition_rsn() {
        use mapping::nm_80211_ap_sec::*;
        // Version 1, group CCMP, pairwise CCMP, AKMs PSK + SAE.
        let body = [
            1, 0, 0x00, 0x0f, 0xac, 4, 1, 0, 0x00, 0x0f, 0xac, 4, 2, 0, 0x00, 0x0f, 0xac, 2,
            0x00, 0x0f, 0xac, 8,
        ];
        let ies = [&[0, 2, b'a', b'b', IE_RSN, body.len() as u8][..], &body].concat();
        let rsn = Ieee80211ElementRsn::parse(find_ie(&ies, IE_RSN).unwrap()).unwrap();
        let flags = rsn_flags(&rsn);
        assert_eq!(flags, GROUP_CCMP | PAIR_CCMP | KEY_MGMT_PSK | KEY_MGMT_SAE);
        assert_eq!(mapping::key_mgmt(true, flags), Some("sae"));
    }

    #[test]
    fn key_mgmt_without_rsn() {
        assert_eq!(mapping::key_mgmt(true, 0), Some("none"));
        assert_eq!(mapping::key_mgmt(false, 0), None);
    }
}
