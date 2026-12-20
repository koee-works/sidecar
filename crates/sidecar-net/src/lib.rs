//! Sidecar's networking policy, kept free of I/O so it can be tested off the Pi.
//!
//! - [`uplink`]: which internet uplink to use (Ethernet, known Wi-Fi, host-shared over USB,
//!   phone hotspot) with hysteresis so it doesn't flap, and when to ask for setup.
//! - [`change`]: apply, wait for the browser to confirm, roll back otherwise.
//! - [`vpn`]: WireGuard config validation and Tailscale preference changes.
//! - [`openvpn`]: strict `.ovpn` import into NetworkManager settings.
//! - [`zerotier`]: ZeroTier network state and the post-join route check.
//! - [`address`]: a stable dashboard address across the USB link's shared and client modes.
//! - [`firewall`]: the nftables table for dashboard reachability and the VPN kill switch.
//! - [`portal`]: signing in to captive portals through a proxy on the USB link.
//! - [`cidr`]: small IPv4/IPv6 prefix helper used by the others.
//!
//! The privileged helper (`sidecar-helper`) feeds these with what NetworkManager and
//! tailscaled report, and carries out the decisions.

pub mod address;
pub mod change;
pub mod cidr;
pub mod firewall;
pub mod openvpn;
pub mod portal;
pub mod uplink;
pub mod vpn;
pub mod zerotier;
