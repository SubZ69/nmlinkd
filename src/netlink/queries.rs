use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use futures::TryStreamExt;
use netlink_packet_route::AddressFamily;
use netlink_packet_route::address::AddressAttribute;
use netlink_packet_route::route::{RouteAddress, RouteAttribute, RouteHeader, RouteType};
use rtnetlink::RouteMessageBuilder;
use tracing::{debug, warn};

use rtnetlink::LinkUnspec;

use crate::Result;
use crate::state::{AddrInfo, SharedState};

/// Format a MAC address from raw bytes (e.g. `[0xAA, 0xBB, ...]` → `"AA:BB:..."`).
pub fn format_mac(bytes: &[u8]) -> String {
    bytes
        .iter()
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(":")
}

/// Query IP addresses for a single interface from netlink.
async fn query_addresses(
    handle: &rtnetlink::Handle,
    ifindex: i32,
) -> (Vec<AddrInfo<Ipv4Addr>>, Vec<AddrInfo<Ipv6Addr>>) {
    let mut ipv4 = Vec::new();
    let mut ipv6 = Vec::new();
    let mut addrs = handle
        .address()
        .get()
        .set_link_index_filter(ifindex as u32)
        .execute();
    while let Ok(Some(msg)) = addrs.try_next().await {
        let prefix_len = msg.header.prefix_len;
        for attr in &msg.attributes {
            match attr {
                AddressAttribute::Address(IpAddr::V4(v4)) => {
                    ipv4.push(AddrInfo {
                        address: *v4,
                        prefix_len,
                    });
                }
                AddressAttribute::Address(IpAddr::V6(v6)) => {
                    ipv6.push(AddrInfo {
                        address: *v6,
                        prefix_len,
                    });
                }
                _ => {}
            }
        }
    }
    (ipv4, ipv6)
}

/// Load IP addresses and default gateways into the shared state.
pub async fn load_initial_addresses(
    handle: &rtnetlink::Handle,
    shared: &SharedState,
) -> Result<()> {
    let state = shared.read().await;
    let ifindexes: Vec<i32> = state.devices.keys().copied().collect();
    drop(state);

    for ifindex in ifindexes {
        let (ipv4, ipv6) = query_addresses(handle, ifindex).await;
        let mut state = shared.write().await;
        if let Some(dev) = state.devices.get_mut(&ifindex) {
            debug!(iface = %dev.name, ipv4 = ipv4.len(), ipv6 = ipv6.len(), "loaded addresses");
            dev.ipv4_addrs = ipv4;
            dev.ipv6_addrs = ipv6;
        }
    }

    load_default_gateways(handle, shared).await?;
    reload_nameservers(shared).await;

    Ok(())
}

/// Load default gateways for both IPv4 and IPv6.
pub async fn load_default_gateways(handle: &rtnetlink::Handle, shared: &SharedState) -> Result<()> {
    let route_msg = RouteMessageBuilder::<Ipv4Addr>::new().build();
    let mut routes = handle.route().get(route_msg).execute();
    while let Some(msg) = routes.try_next().await? {
        let no_gw = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        if let Some((gw, idx, metric, in_main)) = parse_default_gateway(&msg, no_gw, |a| match a {
            RouteAddress::Inet(ip) => Some(IpAddr::V4(*ip)),
            _ => None,
        }) {
            let mut state = shared.write().await;
            if let Some(dev) = state.devices.get_mut(&idx)
                && let IpAddr::V4(v4) = gw
                && keep_default(&mut dev.gateway4, &mut dev.metric4, v4, metric, in_main)
            {
                debug!(iface = %dev.name, gateway = %v4, metric, in_main, "loaded IPv4 default gateway");
            }
        }
    }

    let route_msg = RouteMessageBuilder::<Ipv6Addr>::new().build();
    let mut routes = handle.route().get(route_msg).execute();
    while let Some(msg) = routes.try_next().await? {
        let no_gw = IpAddr::V6(Ipv6Addr::UNSPECIFIED);
        if let Some((gw, idx, metric, in_main)) = parse_default_gateway(&msg, no_gw, |a| match a {
            RouteAddress::Inet6(ip) => Some(IpAddr::V6(*ip)),
            _ => None,
        }) {
            let mut state = shared.write().await;
            if let Some(dev) = state.devices.get_mut(&idx)
                && let IpAddr::V6(v6) = gw
                && keep_default(&mut dev.gateway6, &mut dev.metric6, v6, metric, in_main)
            {
                debug!(iface = %dev.name, gateway = %v6, metric, in_main, "loaded IPv6 default gateway");
            }
        }
    }

    Ok(())
}

/// Keep the best default route: lowest main-table metric, else the first route from
/// another table (gateway only). Returns whether it was kept.
fn keep_default<A>(
    gateway: &mut Option<A>,
    best_metric: &mut Option<u32>,
    addr: A,
    metric: u32,
    in_main: bool,
) -> bool {
    let better = if in_main {
        best_metric.is_none_or(|best| metric < best)
    } else {
        best_metric.is_none() && gateway.is_none()
    };
    if better {
        *gateway = Some(addr);
        if in_main {
            *best_metric = Some(metric);
        }
    }
    better
}

/// Extract (gateway, ifindex, metric, in_main_table) from a unicast default route
/// message (prefix_len == 0). Metric defaults to 0 (kernel's default priority) when the
/// route doesn't set one. The table comes from `RTA_TABLE` (ids > 255), else the header.
/// A missing gateway (e.g. `default dev wg0`) reports `no_gw`. Routes of the other family
/// are skipped: with IPv6 disabled, an IPv6 dump returns all routes.
fn parse_default_gateway(
    msg: &netlink_packet_route::route::RouteMessage,
    no_gw: IpAddr,
    extract_gw: impl Fn(&RouteAddress) -> Option<IpAddr>,
) -> Option<(IpAddr, i32, u32, bool)> {
    let family = if no_gw.is_ipv4() { AddressFamily::Inet } else { AddressFamily::Inet6 };
    if msg.header.address_family != family
        || msg.header.destination_prefix_length != 0
        || msg.header.kind != RouteType::Unicast
    {
        return None;
    }
    let mut gateway = None;
    let mut oif = None;
    let mut metric = 0;
    let mut table = u32::from(msg.header.table);
    for attr in &msg.attributes {
        match attr {
            RouteAttribute::Gateway(addr) => gateway = extract_gw(addr),
            RouteAttribute::Oif(idx) => oif = Some(*idx as i32),
            RouteAttribute::Priority(p) => metric = *p,
            RouteAttribute::Table(t) => table = *t,
            _ => {}
        }
    }
    let in_main = table == u32::from(RouteHeader::RT_TABLE_MAIN);
    oif.map(|idx| (gateway.unwrap_or(no_gw), idx, metric, in_main))
}

/// Reload IP addresses for a single interface.
pub async fn reload_addresses_for(handle: &rtnetlink::Handle, ifindex: i32, shared: &SharedState) {
    let (ipv4, ipv6) = query_addresses(handle, ifindex).await;
    let mut state = shared.write().await;
    if let Some(dev) = state.devices.get_mut(&ifindex) {
        dev.ipv4_addrs = ipv4;
        dev.ipv6_addrs = ipv6;
        debug!(iface = %dev.name, "reloaded addresses");
    }
}

type GatewaySnapshot = (Option<Ipv4Addr>, Option<Ipv6Addr>, Option<u32>, Option<u32>);

/// Reload default gateways for all devices, returning ifindexes whose gateway or metric changed.
pub async fn reload_gateways(handle: &rtnetlink::Handle, shared: &SharedState) -> Vec<i32> {
    let before: std::collections::HashMap<i32, GatewaySnapshot> = {
        let mut state = shared.write().await;
        let before = state
            .devices
            .values()
            .map(|d| (d.ifindex, (d.gateway4, d.gateway6, d.metric4, d.metric6)))
            .collect();
        for dev in state.devices.values_mut() {
            dev.gateway4 = None;
            dev.gateway6 = None;
            dev.metric4 = None;
            dev.metric6 = None;
        }
        before
    };

    if let Err(e) = load_default_gateways(handle, shared).await {
        warn!("failed to reload gateways: {e}");
    }

    let state = shared.read().await;
    state
        .devices
        .values()
        .filter(|d| {
            before.get(&d.ifindex) != Some(&(d.gateway4, d.gateway6, d.metric4, d.metric6))
        })
        .map(|d| d.ifindex)
        .collect()
}

/// Set a network interface up or down via rtnetlink.
async fn link_set(handle: &rtnetlink::Handle, ifindex: i32, up: bool) -> Result<()> {
    let builder = rtnetlink::LinkMessageBuilder::<LinkUnspec>::new().index(ifindex as u32);
    let msg = if up { builder.up() } else { builder.down() }.build();
    handle.link().set(msg).execute().await?;
    Ok(())
}

pub async fn link_set_up(handle: &rtnetlink::Handle, ifindex: i32) -> Result<()> {
    link_set(handle, ifindex, true).await
}

pub async fn link_set_down(handle: &rtnetlink::Handle, ifindex: i32) -> Result<()> {
    link_set(handle, ifindex, false).await
}

/// Parse nameservers from resolv.conf files.
/// Tries /run/systemd/resolve/resolv.conf first (systemd-resolved upstream DNS),
/// falls back to /etc/resolv.conf if not available.
pub async fn reload_nameservers(shared: &SharedState) {
    let resolv_paths = ["/run/systemd/resolve/resolv.conf", "/etc/resolv.conf"];

    for path in &resolv_paths {
        if let Ok(contents) = tokio::fs::read_to_string(path).await {
            let servers: Vec<String> = contents
                .lines()
                .filter_map(|line| {
                    let line = line.trim();
                    if line.starts_with("nameserver") {
                        line.split_whitespace().nth(1).map(String::from)
                    } else {
                        None
                    }
                })
                .collect();

            if !servers.is_empty() {
                debug!(path, count = servers.len(), "loaded nameservers");
                shared.write().await.nameservers = servers;
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::keep_default;

    #[test]
    fn main_table_default_wins_by_metric() {
        let (mut gw, mut metric) = (None, None);
        // Other table: gateway only.
        assert!(keep_default(&mut gw, &mut metric, 1, 0, false));
        assert_eq!((gw, metric), (Some(1), None));
        // Main table: replaces it, then only a lower metric does.
        assert!(keep_default(&mut gw, &mut metric, 2, 600, true));
        assert!(!keep_default(&mut gw, &mut metric, 3, 700, true));
        assert!(keep_default(&mut gw, &mut metric, 4, 100, true));
        assert!(!keep_default(&mut gw, &mut metric, 5, 0, false));
        assert_eq!((gw, metric), (Some(4), Some(100)));
    }
}
