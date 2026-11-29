//! Read-only Wi-Fi information via nl80211.
//!
//! Only reads the kernel's cached BSS table (`NL80211_CMD_GET_SCAN` dump):
//! never triggers a scan or changes anything. Scanning and association belong
//! to the Wi-Fi daemon (iwd, wpa_supplicant).

use futures::TryStreamExt;
use tracing::{debug, warn};
use wl_nl80211::{Nl80211Attr, Nl80211BssInfo, Nl80211Error, Nl80211Handle};

use super::queries::format_mac;
use crate::state::WifiInfo;

const NL80211_BSS_STATUS_ASSOCIATED: u32 = 1;
/// Information element ID for the SSID.
const IE_SSID: u8 = 0;

/// Query the BSS the interface is associated with. Returns `None` when not
/// associated or on error.
pub async fn query_wifi_info(ifindex: u32) -> Option<WifiInfo> {
    let (conn, handle, _) = wl_nl80211::new_connection()
        .map_err(|e| warn!("nl80211: connection failed: {e}"))
        .ok()?;
    let conn_task = tokio::spawn(conn);

    let info = associated_bss(handle, ifindex)
        .await
        .map_err(|e| warn!(ifindex, "nl80211: scan dump failed: {e}"))
        .ok()
        .flatten();
    conn_task.abort();

    debug!(ifindex, ?info, "nl80211: associated BSS");
    info
}

async fn associated_bss(
    handle: Nl80211Handle,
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
            // mBm = 1/100 dBm
            Nl80211BssInfo::SignalMbm(mbm) => info.signal_dbm = mbm / 100,
            Nl80211BssInfo::RawInformationElements(ies) => {
                info.ssid = ssid_from_ies(ies).unwrap_or_default();
            }
            _ => {}
        }
    }
    info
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
