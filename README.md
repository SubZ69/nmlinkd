# nmlinkd

[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Release](https://img.shields.io/github/v/release/subz69/nmlinkd)](../../releases)
[![AUR](https://img.shields.io/aur/version/nmlinkd)](https://aur.archlinux.org/packages/nmlinkd)

**Native GNOME/KDE network indicator for systemd-networkd, iwd, dhcpcd. No NetworkManager required.**

![Screenshot](assets/screenshot.png)

## Why nmlinkd?

GNOME, KDE Plasma, COSMIC and most Linux desktops display network status by talking to NetworkManager over D-Bus. If you've chosen a different stack (systemd-networkd, dhcpcd, iwd, ifupdown, or manual config), that indicator goes silent.

nmlinkd is a tiny daemon that reads network state directly from the Linux kernel via netlink and re-exposes it through the NetworkManager D-Bus API. Your desktop sees a "NetworkManager", but it's just nmlinkd mirroring whatever the kernel actually has.

Read-only by design: configuration lives in your tools of choice; nmlinkd only reflects the state. The only actions are turning interfaces and the Wi-Fi radio on and off.

## Features

Works with any DE that consumes the NetworkManager D-Bus API (GNOME, KDE Plasma, Cinnamon, Budgie, MATE, COSMIC).

- Network status indicator (wired, Wi-Fi, WireGuard)
- Wi-Fi status: network name (SSID), signal strength, speed, frequency
- Wi-Fi on/off toggle (via rfkill, works with iwd and wpa_supplicant)
- Real internet connectivity detection (captive portals, dead gateways)
- Enable/disable interfaces from the indicator
- Connection details panel
- WireGuard toggle (treated as VPN entry)
- Hotplug support (USB ethernet adapters, Wi-Fi daemon restarts, etc.)
- D-Bus activated (starts automatically when needed)

## Installation

> [!WARNING]
> nmlinkd requires an already-configured alternative to NetworkManager (systemd-networkd, dhcpcd, iwd, ...) managing your interfaces. Don't disable NetworkManager unless you have one. Both claim the same D-Bus name and cannot run together, and without an alternative you'll lose network connectivity.

### Arch Linux (AUR)

```bash
yay -S nmlinkd
```

### Pre-built binaries

See [Releases](../../releases) for pre-built tarballs (includes an `INSTALL` file listing where each file goes, for packagers).

## Requirements

- Linux kernel with netlink support (any modern kernel)
- D-Bus system bus
- Root privileges (required for netlink socket and D-Bus system bus)

> [!IMPORTANT]
> Conflicts with NetworkManager — cannot run simultaneously.

## How it works

```
Linux Kernel → netlink → D-Bus → Desktop Environment
```

nmlinkd subscribes to kernel netlink events:
- `RTMGRP_LINK` - interface up/down, flags
- `RTMGRP_IPV4_IFADDR` / `RTMGRP_IPV6_IFADDR` - IP address changes
- `RTMGRP_IPV4_ROUTE` / `RTMGRP_IPV6_ROUTE` - routing table changes

For Wi-Fi, it also reads:
- nl80211 - associated network (SSID, BSSID, frequency) and live signal/bitrate, refreshed every 6 seconds. Never triggers a scan.
- rfkill - radio on/off state; the Wi-Fi toggle writes to `/dev/rfkill`

It translates these into NetworkManager D-Bus API signals and properties that desktop environments expect.

## Configuration

nmlinkd works out of the box with no configuration. To tune the HTTP connectivity check, copy [`dist/nmlinkd.conf.example`](dist/nmlinkd.conf.example) to `/etc/nmlinkd/nmlinkd.conf` and edit it:

```toml
[connectivity]
enabled = true
uri = "http://nmcheck.gnome.org/check_network_status.txt"
response = "NetworkManager is online"
interval_secs = 300
timeout_secs = 20
```

`uri` and `response` must be changed together: the expected response depends on the vendor endpoint chosen.

> [!NOTE]
> `response` is ignored if the response carries an `X-NetworkManager-Status: online` header (e.g. Ubuntu's endpoint).

## Limitations

- **Read-only**: Cannot create or edit connections from Settings (network config lives in files/tools)
- **Wi-Fi: current network only**: shows the network you're connected to, no list of available networks and no scanning. Choosing or joining a network is done with your Wi-Fi tool (`iwctl`, `wpa_cli`, iwgtk, ...).
- **Wi-Fi control is on/off only**: the toggle and Connect/Disconnect switch the radio (like airplane mode for Wi-Fi), as Ethernet's is link up/down.

## License

Copyright (C) 2026 subz69  
Licensed under [MIT](LICENSE)
