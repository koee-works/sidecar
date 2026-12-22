//! Where things are. Everything hangs off one root, so tests can use a temporary folder.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct Paths {
    root: PathBuf,
}

/// Everything an update may change, so everything that's copied first and put back if it
/// fails. The owner's data (/var/lib/sidecar) isn't here: an update never touches it.
pub const MANAGED: &[&str] = &[
    "usr/local",
    "usr/lib/sysusers.d/authelia.conf",
    "usr/lib/sysusers.d/guacd.conf",
    "etc/systemd/system",
    "etc/caddy",
    "etc/sidecar",
    "etc/authelia/configuration.yml",
    "etc/NetworkManager/conf.d",
    "etc/NetworkManager/dnsmasq-shared.d",
];

/// The folders a payload may hold files for.
pub const PAYLOAD_DIRS: &[&str] = &["usr/local", "usr/lib/sysusers.d", "etc/systemd/system"];

/// Authelia's sign-in database. A newer Authelia upgrades it in place and an older one can't
/// read the result, so it goes back together with the program.
pub const AUTHELIA_DB_DIR: &str = "var/lib/authelia";

impl Paths {
    pub fn new(root: impl Into<PathBuf>) -> Paths {
        Paths { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// A path on the system, given without its leading slash.
    pub fn system(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// The updater's own folder.
    pub fn state(&self, rel: &str) -> PathBuf {
        self.root.join("var/lib/sidecar-update").join(rel)
    }

    /// Gone after a restart.
    pub fn runtime(&self, rel: &str) -> PathBuf {
        self.root.join("run/sidecar-update").join(rel)
    }

    pub fn version_file(&self) -> PathBuf {
        self.system("usr/local/share/sidecar/VERSION")
    }

    pub fn installed_version(&self) -> String {
        std::fs::read_to_string(self.version_file())
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }
}
