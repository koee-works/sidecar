//! `addon.toml`: what an add-on is and what it needs.
//!
//! The format is closed on purpose. Unknown keys are refused, and there is no way to pass raw
//! container options, so an add-on can only ask for things Sidecar can explain to its owner.
//! Files the owner installs from come from anyone, so every field that ends up in a unit, a
//! Caddy site or a firewall rule is checked here.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Far more than an add-on needs; keeps a wrong file from getting any further.
pub const MAX_FILE_BYTES: usize = 16 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub id: String,
    pub name: String,
    pub summary: String,
    /// A Lucide icon in the dashboard's sprite.
    pub icon: String,
    pub version: String,
    #[serde(default)]
    pub website: Option<String>,
    /// `registry/name@sha256:<digest>`: always one exact build.
    pub image: String,
    /// Shown before installing, and used to check for room.
    pub download_mb: u32,
    /// Where the container keeps its own data. Encrypted on the Sidecar.
    pub data: String,
    /// Shell script that starts the program, for an image that can't start by itself in
    /// Sidecar's box. Runs inside the container, so it can do no more than the program could.
    // Left out of the saved list when unused, so the Sidecar version before can still read it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
    /// Account inside the container, for a program that refuses to be root there.
    #[serde(default, skip_serializing_if = "is_root")]
    pub user: u16,
    /// For what must never stay open once the vault locks, such as passwords: the owner can't
    /// set it to keep running then.
    #[serde(default, skip_serializing_if = "is_false")]
    pub locks_with_vault: bool,
    pub page: Page,
    pub needs: Needs,
    #[serde(default)]
    pub folders: Vec<Folder>,
    /// Fixed environment variables. `{address}` and `{dashboard}` in a value become the
    /// add-on's own address on this Sidecar and the dashboard's.
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub settings: Vec<Setting>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    /// The port the app's web page listens on inside the container.
    pub port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Needs {
    #[serde(default)]
    pub network: Network,
    pub memory_mb: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Network {
    /// The page works; the add-on can't start any connection.
    #[default]
    None,
    /// The internet, but not the local network, home services or the Sidecar itself.
    Internet,
    /// The internet, the local network and home services, but not the Sidecar itself.
    Home,
}

/// A folder the owner fills from the Files page. The add-on can only read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Folder {
    pub name: String,
    /// Where the container sees it.
    pub path: String,
}

/// A choice the owner makes on the Add-ons page, passed on as an environment variable.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Setting {
    pub key: String,
    pub label: String,
    pub env: String,
    pub default: String,
    pub choices: Vec<Choice>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

fn is_root(user: &u16) -> bool {
    *user == 0
}

fn is_false(b: &bool) -> bool {
    !b
}

/// Lowercase letters, digits and dashes; short enough for a Linux user name with a prefix.
pub fn valid_id(id: &str) -> bool {
    (2..=16).contains(&id.len())
        && id.starts_with(|c: char| c.is_ascii_lowercase())
        && !id.ends_with('-')
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Ids that would be mistaken for something else: `music-download` is the unit that downloads
/// Navidrome (its id is `music`), and a double dash starts the encoded form of a name in another
/// alphabet.
fn confusing_id(id: &str) -> bool {
    id.ends_with("-download") || id.contains("--")
}

fn valid_text(s: &str, max: usize) -> bool {
    // Invisible characters and ones that reorder text could make a name read as another.
    let hidden = |c: char| {
        c.is_control()
            || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}')
    };
    !s.trim().is_empty() && s.len() <= max && !s.chars().any(hidden)
}

/// Lines of plain text; tabs are fine.
fn valid_script(s: &str) -> bool {
    s.len() <= 4000
        && !s.trim().is_empty()
        && s.lines()
            .all(|l| l.is_empty() || valid_text(&format!("|{}", l.replace('\t', " ")), 500))
}

fn valid_env_name(s: &str) -> bool {
    s.len() <= 64
        && s.starts_with(|c: char| c.is_ascii_uppercase())
        && s.bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

/// An absolute path of plain components, not one of the container's system folders.
fn valid_mount(p: &str) -> bool {
    let Some(rest) = p.strip_prefix('/') else {
        return false;
    };
    let plain = |c: &str| {
        !c.is_empty()
            && !c.starts_with('.')
            && c.bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    };
    p.len() <= 100
        && rest.split('/').all(plain)
        && !matches!(
            rest.split('/').next(),
            Some("proc" | "sys" | "dev" | "etc" | "run" | "tmp")
        )
}

fn valid_image(s: &str) -> bool {
    let Some((name, digest)) = s.split_once("@sha256:") else {
        return false;
    };
    let mut parts = name.split('/');
    let host = parts.next().unwrap_or("");
    let rest: Vec<_> = parts.collect();
    host.contains('.')
        && !rest.is_empty()
        && !host.starts_with(['-', '.'])
        && name.len() <= 200
        && std::iter::once(&host).chain(&rest).all(|p| {
            !p.is_empty()
                && p.bytes().all(|b| {
                    b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'-' | b'_')
                })
        })
        && digest.len() == 64
        && digest
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

impl Manifest {
    pub fn parse(text: &str) -> Result<Self, String> {
        if text.len() > MAX_FILE_BYTES {
            return Err("that file is too big to be an add-on".into());
        }
        let m: Manifest = toml::from_str(text).map_err(|e| {
            let line = e.span().map(|s| text[..s.start].matches('\n').count() + 1);
            match line {
                Some(n) => format!("line {n}: {}", e.message()),
                None => e.message().to_string(),
            }
        })?;
        m.validate()?;
        Ok(m)
    }

    fn validate(&self) -> Result<(), String> {
        let check = |ok: bool, what: &str| {
            if ok {
                Ok(())
            } else {
                Err(what.to_string())
            }
        };
        check(
            valid_id(&self.id) && !confusing_id(&self.id),
            "id must be 2 to 16 of a-z, 0-9 and single dashes, and not end in -download",
        )?;
        check(valid_text(&self.name, 32), "name is missing or too long")?;
        check(
            valid_text(&self.summary, 120),
            "summary is missing or too long",
        )?;
        check(valid_id(&self.icon) || valid_icon(&self.icon), "bad icon")?;
        check(valid_text(&self.version, 32), "bad version")?;
        check(
            self.website
                .as_deref()
                .is_none_or(|w| w.starts_with("https://") && valid_text(w, 200)),
            "website must be an https address",
        )?;
        check(
            valid_image(&self.image),
            "image must be registry/name@sha256:<digest>",
        )?;
        check(
            (1..=4000).contains(&self.download_mb),
            "download_mb out of range",
        )?;
        check(valid_mount(&self.data), "bad data path")?;
        check(
            self.start.as_deref().is_none_or(valid_script),
            "start is empty, too long or has odd characters",
        )?;
        check(self.page.port != 0, "bad page port")?;
        check(
            // Podman starts inside the limit too, and needs a good part of the minimum itself.
            (96..=2048).contains(&self.needs.memory_mb),
            "memory_mb must be 96 to 2048",
        )?;
        check(self.folders.len() <= 4, "at most 4 folders")?;
        let mut mounts = vec![self.data.as_str()];
        let mut names = Vec::new();
        for f in &self.folders {
            check(valid_folder_name(&f.name), "bad folder name")?;
            check(valid_mount(&f.path), "bad folder path")?;
            check(!names.contains(&f.name.as_str()), "folder named twice")?;
            check(
                mounts.iter().all(|m| {
                    let (a, b) = (format!("{m}/"), format!("{}/", f.path));
                    !a.starts_with(&b) && !b.starts_with(&a)
                }),
                "folder paths overlap",
            )?;
            names.push(&f.name);
            mounts.push(&f.path);
        }
        for (k, v) in &self.env {
            check(valid_env_name(k), "bad env name")?;
            check(valid_text(v, 500), "bad env value")?;
        }
        for s in &self.settings {
            check(valid_id(&s.key), "bad setting key")?;
            check(valid_text(&s.label, 60), "bad setting label")?;
            check(
                valid_env_name(&s.env) && !self.env.contains_key(&s.env),
                "bad setting env",
            )?;
            check(
                !s.choices.is_empty()
                    && s.choices
                        .iter()
                        .all(|c| valid_text(&c.value, 100) && valid_text(&c.label, 60)),
                "bad setting choices",
            )?;
            check(s.allows(&s.default), "setting default isn't a choice")?;
        }
        Ok(())
    }

    pub fn setting(&self, key: &str) -> Option<&Setting> {
        self.settings.iter().find(|s| s.key == key)
    }
}

fn valid_icon(s: &str) -> bool {
    (2..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Letters, digits, spaces and dashes: safe as a directory name and in a URL path.
pub fn valid_folder_name(s: &str) -> bool {
    (1..=32).contains(&s.len())
        && s.trim() == s
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b' ' | b'-'))
}

impl Setting {
    pub fn allows(&self, value: &str) -> bool {
        self.choices.iter().any(|c| c.value == value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MUSIC: &str = crate::CATALOG[0];

    #[test]
    fn parses_music() {
        let m = Manifest::parse(MUSIC).unwrap();
        assert_eq!((m.id.as_str(), m.name.as_str()), ("music", "Navidrome"));
        assert_eq!(m.needs.network, Network::None);
        assert_eq!(m.folders[0].path, "/music");
        let saved = serde_json::to_string(&m).unwrap();
        assert!(!saved.contains("\"start\"") && !saved.contains("\"user\""));
        assert!(!saved.contains("locks_with_vault"));
        assert!(m.setting("scan").unwrap().allows("@every 1h"));
    }

    /// What docs/addons.md tells people to write works.
    #[test]
    fn the_guides_example_is_valid() {
        let guide = include_str!("../../../docs/addons.md");
        let example = guide.split("```toml\n").nth(1).unwrap();
        let example = example.split("```").next().unwrap();
        let example = example.replace("<64 letters and digits>", &"0a".repeat(32));
        assert_eq!(Manifest::parse(&example).unwrap().id, "recipes");
    }

    #[test]
    fn refuses_what_sidecar_cannot_explain() {
        for (from, to) in [
            // Raw container options and unknown keys.
            ("[page]", "podman_args = [\"--privileged\"]\n[page]"),
            ("network = \"none\"", "network = \"host\""),
            (
                "network = \"none\"",
                "network = \"none\"\nprivileged = true",
            ),
            // A tag can change under us; only a digest can't.
            (
                "navidrome@sha256:9e53a54af883627d7c4ca54a7a11c804e4b89844544eb715656fa93badce0ce4",
                "navidrome:latest",
            ),
            ("image = \"ghcr.io", "image = \"--privileged"),
            // Mounts over system folders, relative paths, overlaps.
            ("data = \"/data\"", "data = \"/etc\""),
            ("data = \"/data\"", "data = \"/data/../etc\""),
            ("path = \"/music\"", "path = \"/data/music\""),
            ("path = \"/music\"", "path = \"/music:rw\""),
            ("name = \"Music\"\npath", "name = \"../Music\"\npath"),
            ("id = \"music\"", "id = \"Music/../x\""),
            ("id = \"music\"", "id = \"a-name-that-is-too-long\""),
            ("id = \"music\"", "id = \"music-download\""),
            ("id = \"music\"", "id = \"xn--msic-0ra\""),
            // Text that would read as something else, or start a new line in a unit.
            ("name = \"Navidrome\"", "name = \"Navi\\u202Edrome\""),
            ("name = \"Navidrome\"", "name = \"Navidrome\\nUser=root\""),
            ("memory_mb = 384", "memory_mb = 9000"),
            ("memory_mb = 384", "memory_mb = 32"),
            ("default = \"@every 1h\"", "default = \"rm -rf\""),
            ("[page]", "user = 70000\n[page]"),
            ("[page]", "start = \" \"\n[page]"),
            ("[page]", "start = \"exec app\\u001b[2J\"\n[page]"),
            ("[page]", "start = \"exec app \\u202E#\"\n[page]"),
            ("ND_LOGLEVEL = ", "\"ND LOGLEVEL\" = "),
        ] {
            assert!(MUSIC.contains(from), "{from}");
            let bad = MUSIC.replacen(from, to, 1);
            assert!(Manifest::parse(&bad).is_err(), "{to} was accepted");
        }
        let e = Manifest::parse(&MUSIC.replacen("[page]", "root = true\n[page]", 1)).unwrap_err();
        assert!(e.starts_with("line ") && e.contains("`root`"), "{e}");
        let long = format!("{MUSIC}\n#{}", "x".repeat(MAX_FILE_BYTES));
        assert!(Manifest::parse(&long).is_err());
    }
}
