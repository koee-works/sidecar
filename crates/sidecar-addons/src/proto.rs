//! Wire protocol between `sidecar-web` and the add-on manager.
//!
//! Same shape as the helper's: a Unix socket, one JSON [`Request`] line in, one JSON
//! [`Response`] line out. The actions are a closed list; callers name an add-on from the
//! catalog and never pass commands, paths or image names.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::manifest::{Choice, Network};

pub const DEFAULT_SOCKET_PATH: &str = "/run/sidecar-addons/addons.sock";
pub const MAX_REQUEST_BYTES: usize = 16 * 1024;

#[derive(Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Request {
    /// Every add-on, installed or not, and what it's doing.
    List,
    /// The vault opened. `key` (64 hex digits) opens the add-ons' folders and is only good for
    /// that: sidecar-web derives it from the vault key. Starts installed add-ons.
    Unlock { key: String },
    /// The vault locked: stop add-ons and close their folders, except those set to keep
    /// running.
    Lock,
    /// Download and start. Answers at once; [`Request::List`] shows how it goes.
    Install { id: String },
    Remove {
        id: String,
        /// Also erase the add-on's data and folders.
        delete_data: bool,
    },
    /// Fields left out stay as they are. Restarts the add-on when a setting changed.
    SetOptions {
        id: String,
        #[serde(default)]
        settings: BTreeMap<String, String>,
        #[serde(default)]
        keep_running: Option<bool>,
    },
}

/// For logs: never prints the key.
impl std::fmt::Display for Request {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Request::List => write!(f, "list"),
            Request::Unlock { .. } => write!(f, "unlock"),
            Request::Lock => write!(f, "lock"),
            Request::Install { id } => write!(f, "install {id:?}"),
            Request::Remove { id, delete_data } => {
                write!(f, "remove {id:?} (delete data: {delete_data})")
            }
            Request::SetOptions { id, .. } => write!(f, "set options of {id:?}"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum Response {
    Addons(Overview),
    Done,
    Error { message: String },
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Overview {
    /// The manager holds the add-ons' key (the vault is open).
    pub unlocked: bool,
    /// The kernel enforces memory limits. Off on a Pi whose cmdline.txt doesn't turn them on.
    pub memory_limits: bool,
    pub addons: Vec<AddonInfo>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum State {
    /// Not installed.
    Available,
    Installing,
    /// Installed, waiting for the vault to be unlocked.
    Stopped,
    Starting,
    Running,
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AddonInfo {
    pub id: String,
    pub name: String,
    pub summary: String,
    pub icon: String,
    pub version: String,
    pub website: Option<String>,
    pub download_mb: u32,
    pub memory_mb: u32,
    pub network: Network,
    /// Names of the folders the owner fills from the Files page.
    pub folders: Vec<String>,
    pub settings: Vec<SettingInfo>,
    pub state: State,
    /// Why it's `failed`.
    pub error: Option<String>,
    pub keep_running: bool,
    /// Not installed, but its data was kept.
    pub has_kept_data: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SettingInfo {
    pub key: String,
    pub label: String,
    pub value: String,
    pub choices: Vec<Choice>,
}
