//! Finding and downloading updates from the project's GitHub releases.
//!
//! Nothing here is trusted: what's downloaded counts only after its signature checks out.

use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use sidecar_proto::{UpdateOffer, UpdatePhase};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use crate::manifest::{self, Key, Manifest};
use crate::paths::Paths;
use crate::state;
use crate::version::{is_newer, Version};

const RELEASES: &str = "https://github.com/koee-works/sidecar/releases";
const API: &str = "https://api.github.com/repos/koee-works/sidecar/releases?per_page=30";

/// Where updates come from.
pub struct Source {
    list: String,
    downloads: String,
}

impl Default for Source {
    fn default() -> Self {
        // Root sets these for tests; the signature check stays the same.
        let var = |name: &str| std::env::var(name).ok().filter(|v| !v.is_empty());
        Source {
            list: var("SIDECAR_UPDATE_LIST").unwrap_or_else(|| API.into()),
            downloads: var("SIDECAR_UPDATE_DOWNLOADS")
                .unwrap_or_else(|| format!("{RELEASES}/download")),
        }
    }
}

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
}

/// The newest release that's newer than `installed` and carries an update. GitHub's
/// "pre-release" mark is ignored, because every 0.x version has it.
fn newest<'a>(releases: &'a [Release], installed: &str) -> Option<&'a str> {
    releases
        .iter()
        .filter(|r| !r.draft)
        .filter(|r| {
            [manifest::MANIFEST, manifest::SIGNATURE]
                .iter()
                .all(|n| r.assets.iter().any(|a| a.name == *n))
        })
        .filter_map(|r| Some((Version::parse(&r.tag_name)?, r.tag_name.as_str())))
        .filter(|(v, tag)| v.is_release() && is_newer(tag, installed))
        .max_by(|a, b| a.0.cmp(&b.0))
        .map(|(_, tag)| tag)
}

fn curl(url: &str, to: &Path, max_bytes: u64, max_time: Duration) -> Command {
    let mut c = Command::new("curl");
    c.args(["-fsSL", "--retry", "3", "--connect-timeout", "15"])
        .args(["--max-time", &max_time.as_secs().to_string()])
        .args(["--max-filesize", &max_bytes.to_string()])
        // Says no more about this Sidecar than it has to.
        .args(["-A", "sidecar-update"]);
    if url.starts_with("https://") {
        c.args(["--proto", "=https", "--proto-redir", "=https"]);
    }
    c.arg("-o").arg(to).arg("--").arg(url).stdin(Stdio::null());
    c
}

fn get(url: &str, to: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let out = curl(url, to, max_bytes, Duration::from_secs(60))
        .output()
        .context("starting curl")?;
    if !out.status.success() {
        return Err(download_error(
            out.status.code(),
            &String::from_utf8_lossy(&out.stderr),
        ));
    }
    let bytes = std::fs::read(to)?;
    if bytes.len() as u64 > max_bytes {
        bail!("GitHub's answer was too long");
    }
    Ok(bytes)
}

fn download_error(code: Option<i32>, stderr: &str) -> anyhow::Error {
    eprintln!("sidecar-update: curl: {}", stderr.trim());
    match code {
        // Can't resolve, can't connect, timed out, connection broke.
        Some(5 | 6 | 7 | 18 | 28 | 52 | 55 | 56) => {
            anyhow!("couldn't reach GitHub; check the Sidecar's internet connection")
        }
        // Certificate problems: a sign-in page in the way, or a clock that's far off.
        Some(35 | 51 | 58 | 60) => anyhow!(
            "couldn't make a secure connection to GitHub; the network may need you to sign in first"
        ),
        Some(22) => {
            anyhow!("GitHub didn't have the update, or is limiting requests; try again later")
        }
        Some(23) => anyhow!("couldn't save the download; the card may be full"),
        c => anyhow!("the download failed (curl {})", c.unwrap_or(-1)),
    }
}

/// Looks for a newer version. Its signature is checked now, so only real updates are offered.
pub fn check(p: &Paths, source: &Source, key: &Key) -> Result<Option<UpdateOffer>> {
    let dir = p.state("available");
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let list = get(&source.list, &dir.join("releases.json"), 16 * 1024 * 1024)?;
    let releases: Vec<Release> =
        serde_json::from_slice(&list).context("GitHub's list of versions made no sense")?;
    std::fs::remove_file(dir.join("releases.json"))?;
    let Some(tag) = newest(&releases, &p.installed_version()) else {
        return Ok(None);
    };
    for name in [manifest::MANIFEST, manifest::SIGNATURE] {
        get(
            &format!("{}/{tag}/{name}", source.downloads),
            &dir.join(name),
            manifest::MAX_MANIFEST_BYTES,
        )?;
    }
    let m = read_verified(&dir, key)?;
    if m.version != tag {
        bail!("the update for {tag} says it's {}", m.version);
    }
    Ok(Some(UpdateOffer {
        url: format!("{RELEASES}/tag/{tag}"),
        size: m.payload.size,
        version: m.version,
    }))
}

/// The manifest in `dir`, if Sidecar's key signed it.
pub fn read_verified(dir: &Path, key: &Key) -> Result<Manifest> {
    let read = |name: &str| {
        std::fs::read(dir.join(name)).with_context(|| format!("reading the update's {name}"))
    };
    manifest::verify(&read(manifest::MANIFEST)?, &read(manifest::SIGNATURE)?, key)
}

/// Downloads the payload next to its manifest, reporting progress, and checks it.
pub fn payload(p: &Paths, source: &Source, m: &Manifest, dir: &Path) -> Result<()> {
    let to = dir.join(&m.payload.name);
    state::set_activity(p, UpdatePhase::Downloading, Some(0));
    if m.payload.check(&to).is_ok() {
        return Ok(()); // downloaded before, and never installed
    }
    let _ = std::fs::remove_file(&to);
    let url = format!("{}/{}/{}", source.downloads, m.version, m.payload.name);
    let mut child = curl(&url, &to, m.payload.size, Duration::from_secs(3600))
        .stderr(Stdio::piped())
        .spawn()
        .context("starting curl")?;
    let mut shown = 0;
    loop {
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                let mut err = String::new();
                if let Some(mut e) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut e, &mut err);
                }
                return Err(download_error(status.code(), &err));
            }
            break;
        }
        std::thread::sleep(Duration::from_millis(500));
        let done = std::fs::metadata(&to).map(|m| m.len()).unwrap_or(0);
        let percent = (done * 100 / m.payload.size.max(1)).min(100) as u8;
        if percent != shown {
            shown = percent;
            state::set_activity(p, UpdatePhase::Downloading, Some(percent));
        }
    }
    m.payload.check(&to)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn release(tag: &str, with_update: bool) -> Release {
        let mut assets = vec![format!("sidecar-{tag}-pi4-arm64.img.xz")];
        if with_update {
            assets.push(manifest::MANIFEST.into());
            assets.push(manifest::SIGNATURE.into());
        }
        Release {
            tag_name: tag.into(),
            draft: false,
            assets: assets.into_iter().map(|name| Asset { name }).collect(),
        }
    }

    #[test]
    fn picks_the_newest_release_with_an_update() {
        let mut releases = vec![
            release("v0.5.0", true),
            release("v0.10.0", true),
            release("v0.9.0", true),
            release("v0.11.0", false),
            release("v0.12.0-rc1", true),
            release("nightly", true),
        ];
        assert_eq!(newest(&releases, "v0.4.0-4-g132f368"), Some("v0.10.0"));
        assert_eq!(newest(&releases, "v0.10.0"), None);
        assert_eq!(newest(&releases, "v1.0.0"), None);
        releases[1].draft = true;
        assert_eq!(newest(&releases, "v0.4.1"), Some("v0.9.0"));
    }

    #[test]
    fn checks_downloads_and_refuses_a_forged_update() {
        let (pair, key) = manifest::testing::key_pair();
        let d = tempfile::tempdir().unwrap();
        let web = d.path().join("web");
        let rel = web.join("v1.1.0");
        std::fs::create_dir_all(&rel).unwrap();
        let m = manifest::testing::manifest("v1.1.0");
        let bytes = serde_json::to_vec(&m).unwrap();
        std::fs::write(rel.join(manifest::MANIFEST), &bytes).unwrap();
        std::fs::write(rel.join(manifest::SIGNATURE), pair.sign(&bytes).as_ref()).unwrap();
        std::fs::write(rel.join(&m.payload.name), "abc").unwrap();
        std::fs::write(
            web.join("list.json"),
            r#"[{"tag_name":"v1.1.0","assets":[{"name":"sidecar-update.json"},{"name":"sidecar-update.json.sig"}]}]"#,
        )
        .unwrap();
        // curl reads file:// addresses, so no web server is needed.
        let source = Source {
            list: format!("file://{}/list.json", web.display()),
            downloads: format!("file://{}", web.display()),
        };
        let p = Paths::new(d.path().join("sys"));
        std::fs::create_dir_all(p.version_file().parent().unwrap()).unwrap();
        std::fs::write(p.version_file(), "v1.0.0").unwrap();

        let offer = check(&p, &source, &key).unwrap().unwrap();
        assert_eq!((offer.version.as_str(), offer.size), ("v1.1.0", 3));
        let dir = p.state("available");
        let m = read_verified(&dir, &key).unwrap();
        payload(&p, &source, &m, &dir).unwrap();
        assert_eq!(std::fs::read(dir.join(&m.payload.name)).unwrap(), b"abc");

        // A changed payload, then a changed manifest.
        std::fs::remove_file(dir.join(&m.payload.name)).unwrap();
        std::fs::write(rel.join(&m.payload.name), "abd").unwrap();
        assert!(payload(&p, &source, &m, &dir).is_err());
        std::fs::write(rel.join(manifest::SIGNATURE), [0; 64]).unwrap();
        assert!(check(&p, &source, &key).is_err());

        // Up to date.
        std::fs::write(p.version_file(), "v1.1.0").unwrap();
        assert_eq!(check(&p, &source, &key).unwrap(), None);
    }
}
