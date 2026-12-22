//! Sidecar's updater.
//!
//! An update is a release's `sidecar-update.json` (the [`manifest::Manifest`]), its Ed25519
//! signature, and a payload: the files of the image CI built and boot-tested. The updater
//! checks the signature, keeps a copy of everything it's about to change, installs, and
//! restarts. The new version then runs on trial: if it doesn't come up healthy, or the power
//! goes while files are being copied, the old version is put back. See docs/updates.md.

pub mod fetch;
pub mod health;
pub mod install;
pub mod manifest;
pub mod paths;
pub mod run;
pub mod state;
pub mod version;
