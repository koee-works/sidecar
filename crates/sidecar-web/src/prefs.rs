//! Display preferences (theme), kept on the Sidecar so they follow the user from one host
//! computer to the next. Not secret, so they live outside the vault and work while it's locked.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

/// The theme list generated from design/tokens.json; the only palettes we accept.
const THEMES_JSON: &str = include_str!("../static/themes.json");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Mode {
    System,
    Light,
    Dark,
}

/// How tightly the UI is packed: control heights, padding and small text sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    Dense,
    #[default]
    Standard,
    Comfy,
}

/// The dashboard's left column: icons with names, or icons only.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Sidebar {
    #[default]
    Expanded,
    Collapsed,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Prefs {
    /// A theme id from themes.json, e.g. `sidecar` or `gruvbox`.
    pub palette: String,
    pub mode: Mode,
    /// Missing in files saved before density existed.
    #[serde(default)]
    pub density: Density,
    /// Missing in files saved before the sidebar could collapse.
    #[serde(default)]
    pub sidebar: Sidebar,
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            palette: "sidecar".into(),
            mode: Mode::System,
            density: Density::Standard,
            sidebar: Sidebar::Expanded,
        }
    }
}

pub fn is_known_palette(id: &str) -> bool {
    #[derive(Deserialize)]
    struct Theme {
        id: String,
    }
    let themes: Vec<Theme> = serde_json::from_str(THEMES_JSON).unwrap_or_default();
    themes.iter().any(|t| t.id == id)
}

pub struct PrefsStore {
    path: PathBuf,
    lock: Mutex<()>,
}

impl PrefsStore {
    pub fn new(path: PathBuf) -> Self {
        PrefsStore {
            path,
            lock: Mutex::new(()),
        }
    }

    /// The saved preferences, or the defaults if none are saved or the file is unreadable
    /// or names a theme that no longer exists.
    pub fn get(&self) -> Prefs {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        read(&self.path)
            .filter(|p| is_known_palette(&p.palette))
            .unwrap_or_default()
    }

    pub fn set(&self, prefs: &Prefs) -> Result<()> {
        let _g = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(dir) = self.path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
        }
        crate::vault::write_atomic(&self.path, &serde_json::to_vec_pretty(prefs)?)
    }
}

fn read(path: &Path) -> Option<Prefs> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn themes_manifest_parses_and_has_default() {
        assert!(is_known_palette("sidecar"));
        assert!(is_known_palette("gruvbox"));
        assert!(!is_known_palette("../etc"));
    }

    #[test]
    fn round_trip_and_fallback() {
        let tmp = tempfile::tempdir().unwrap();
        let store = PrefsStore::new(tmp.path().join("prefs.json"));
        assert_eq!(store.get(), Prefs::default());
        let p = Prefs {
            palette: "nord".into(),
            mode: Mode::Dark,
            density: Density::Comfy,
            sidebar: Sidebar::Collapsed,
        };
        store.set(&p).unwrap();
        assert_eq!(store.get(), p);
        std::fs::write(
            tmp.path().join("prefs.json"),
            br#"{"palette":"gone","mode":"dark"}"#,
        )
        .unwrap();
        assert_eq!(store.get(), Prefs::default());
        // Saved by a version that didn't know about density or the sidebar yet.
        std::fs::write(
            tmp.path().join("prefs.json"),
            br#"{"palette":"nord","mode":"dark"}"#,
        )
        .unwrap();
        let old = store.get();
        assert_eq!(old.palette, "nord");
        assert_eq!(old.sidebar, Sidebar::Expanded);
    }
}
