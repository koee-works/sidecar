//! Add-ons: optional apps (music, later AI and a calendar) that Sidecar runs in containers.
//!
//! This library holds what `sidecar-web` and the manager share or can test without a system:
//! the manifest, the wire protocol, and the rendering of container, front-door and firewall
//! configuration. The manager itself (`src/main.rs`) runs as root and applies it.
//! See docs/addons.md.

use std::fmt::Write;

use hkdf::Hkdf;
use sha2::Sha256;
use zeroize::Zeroizing;

pub mod manifest;
pub mod proto;
pub mod render;
pub mod sync;

/// Where everything belonging to add-ons lives.
pub const STATE_DIR: &str = "/var/lib/sidecar-addons";

/// Manifests of the reviewed add-ons, built in: they are as trustworthy as Sidecar itself.
pub const CATALOG: &[&str] = &[
    include_str!("../../../deploy/addons/music/addon.toml"),
    include_str!("../../../deploy/addons/kiwix/addon.toml"),
    include_str!("../../../deploy/addons/freshrss/addon.toml"),
    include_str!("../../../deploy/addons/vaultwarden/addon.toml"),
];

/// Icons the dashboard has.
const ICONS: &str = include_str!("../../../design/icons.json");

/// The icon to show: a file can name one this Sidecar doesn't have.
pub fn icon_or_default(name: &str) -> &str {
    if ICONS.contains(&format!("\"{name}\"")) {
        name
    } else {
        "blocks"
    }
}

/// The built-in catalog, parsed. A test keeps every entry valid.
pub fn catalog() -> Vec<manifest::Manifest> {
    CATALOG
        .iter()
        .map(|text| manifest::Manifest::parse(text).expect("built-in manifests are valid"))
        .collect()
}

/// The key `sidecar-web` hands the manager, as hex: derived from the vault's key, so it opens
/// add-on folders but never the vault's own notes, files and passwords.
pub fn key_for_manager(vault_key: &[u8; 32]) -> Zeroizing<String> {
    let mut key = Zeroizing::new([0u8; 32]);
    Hkdf::<Sha256>::new(None, vault_key)
        .expand(b"sidecar add-ons v1", &mut key[..])
        .expect("32 bytes is a valid length");
    let mut hex = Zeroizing::new(String::with_capacity(64));
    for b in key.iter() {
        write!(hex, "{b:02x}").expect("writing to a string");
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_valid_and_unique() {
        let all = catalog();
        let mut ids: Vec<_> = all.iter().map(|m| m.id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), all.len());
        assert_eq!(all[0].id, "music");
        assert!(all.iter().all(|m| icon_or_default(&m.icon) == m.icon));
    }

    #[test]
    fn unknown_icons_get_a_default() {
        assert_eq!(icon_or_default("music"), "music");
        assert_eq!(icon_or_default("no-such-icon"), "blocks");
        assert!(ICONS.contains("\"blocks\""));
    }

    #[test]
    fn manager_never_gets_the_vault_key() {
        let hex = key_for_manager(&[7; 32]);
        assert_eq!(hex.len(), 64);
        assert_ne!(*hex, "07".repeat(32));
        assert_eq!(hex, key_for_manager(&[7; 32]));
    }
}
