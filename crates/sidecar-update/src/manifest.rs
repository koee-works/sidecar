//! What an update says about itself, and the signature that makes it trustworthy.

use anyhow::{bail, ensure, Context, Result};
use base64::Engine;
use ring::{digest, signature};
use serde::{Deserialize, Serialize};
use std::io::Read;
use std::path::Path;

use crate::version::Version;

/// A release's assets.
pub const MANIFEST: &str = "sidecar-update.json";
pub const SIGNATURE: &str = "sidecar-update.json.sig";

/// Says what the signature is for, so one made for something else can't pass as an update.
pub const KIND: &str = "sidecar-update";
/// Changes only when older updaters couldn't install the payload.
pub const FORMAT: u32 = 1;

pub const MAX_MANIFEST_BYTES: u64 = 64 * 1024;
pub const MAX_PAYLOAD_BYTES: u64 = 512 * 1024 * 1024;

/// The release signing key's public half. The private half is the repository's
/// `SIDECAR_UPDATE_KEY` secret, used only by .github/workflows/release.yml.
pub const RELEASE_KEY: &str = include_str!("../../../deploy/update/release-key.pub");

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    pub kind: String,
    pub format: u32,
    pub version: String,
    pub payload: Payload,
    /// Debian packages this version needs. Missing ones are installed first.
    #[serde(default)]
    pub packages: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Payload {
    /// The release asset's file name.
    pub name: String,
    pub size: u64,
    pub sha256: String,
    /// Room the unpacked files take, in bytes.
    pub unpacked: u64,
}

/// An Ed25519 public key.
pub struct Key([u8; 32]);

impl Key {
    /// Reads the PEM that `openssl pkey -pubout` writes.
    pub fn from_pem(pem: &str) -> Result<Key> {
        // Everything before the key itself in an Ed25519 SubjectPublicKeyInfo.
        const PREFIX: [u8; 12] = [
            0x30, 0x2a, 0x30, 0x05, 0x06, 0x03, 0x2b, 0x65, 0x70, 0x03, 0x21, 0x00,
        ];
        let body: String = pem
            .lines()
            .map(str::trim)
            .skip_while(|l| *l != "-----BEGIN PUBLIC KEY-----")
            .skip(1)
            .take_while(|l| *l != "-----END PUBLIC KEY-----")
            .collect();
        let der = base64::engine::general_purpose::STANDARD
            .decode(body)
            .context("reading the update key")?;
        let key = der
            .strip_prefix(&PREFIX)
            .and_then(|k| <[u8; 32]>::try_from(k).ok());
        match key {
            Some(k) => Ok(Key(k)),
            None => bail!("this Sidecar has no usable update key"),
        }
    }
}

/// Checks the signature first, then reads the manifest from exactly the signed bytes.
pub fn verify(bytes: &[u8], sig: &[u8], key: &Key) -> Result<Manifest> {
    signature::UnparsedPublicKey::new(&signature::ED25519, &key.0)
        .verify(bytes, sig)
        .map_err(|_| anyhow::anyhow!("the update isn't signed by Sidecar's key"))?;
    let m: Manifest = serde_json::from_slice(bytes).context("reading the update's description")?;
    ensure!(m.kind == KIND, "that file isn't a Sidecar update");
    ensure!(
        m.format == FORMAT,
        "this update needs a newer updater; install the version before it first"
    );
    ensure!(
        Version::parse(&m.version).is_some(),
        "the update's version is malformed"
    );
    let p = &m.payload;
    ensure!(
        p.name.starts_with("sidecar-update-")
            && p.name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)),
        "the update's file name is malformed"
    );
    ensure!(
        p.size <= MAX_PAYLOAD_BYTES && p.unpacked <= 4 * MAX_PAYLOAD_BYTES,
        "the update is too large"
    );
    ensure!(
        m.packages.iter().all(|p| is_package_name(p)),
        "the update lists a malformed package name"
    );
    Ok(m)
}

fn is_package_name(p: &str) -> bool {
    p.len() >= 2
        && p.as_bytes()[0].is_ascii_alphanumeric()
        && p.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"+-.".contains(&b))
}

impl Payload {
    pub fn check(&self, file: &Path) -> Result<()> {
        let mut f =
            std::fs::File::open(file).with_context(|| format!("opening {}", file.display()))?;
        ensure!(
            f.metadata()?.len() == self.size,
            "the download is incomplete"
        );
        let mut ctx = digest::Context::new(&digest::SHA256);
        let mut buf = vec![0; 256 * 1024];
        loop {
            let n = f.read(&mut buf)?;
            if n == 0 {
                break;
            }
            ctx.update(&buf[..n]);
        }
        let sum: String = ctx
            .finish()
            .as_ref()
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        ensure!(sum == self.sha256, "the download is damaged");
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod testing {
    use super::*;
    use ring::signature::KeyPair;

    pub fn key_pair() -> (signature::Ed25519KeyPair, Key) {
        let pair = signature::Ed25519KeyPair::from_seed_unchecked(&[7; 32]).unwrap();
        let public = Key(pair.public_key().as_ref().try_into().unwrap());
        (pair, public)
    }

    pub fn manifest(version: &str) -> Manifest {
        Manifest {
            kind: KIND.into(),
            format: FORMAT,
            version: version.into(),
            payload: Payload {
                name: format!("sidecar-update-{version}.tar.xz"),
                size: 3,
                // "abc"
                sha256: "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
                unpacked: 10,
            },
            packages: vec!["rsync".into()],
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_its_own_signature() {
        let (pair, key) = testing::key_pair();
        let m = testing::manifest("v1.2.3");
        let bytes = serde_json::to_vec(&m).unwrap();
        let sig = pair.sign(&bytes);
        assert_eq!(verify(&bytes, sig.as_ref(), &key).unwrap(), m);

        let mut changed = bytes.clone();
        *changed.last_mut().unwrap() ^= 1;
        assert!(verify(&changed, sig.as_ref(), &key).is_err());
        assert!(verify(&bytes, b"", &key).is_err());
        assert!(verify(&bytes, sig.as_ref(), &Key([1; 32])).is_err());
    }

    #[test]
    fn refuses_signed_things_that_arent_updates() {
        let (pair, key) = testing::key_pair();
        let changes: [fn(&mut Manifest); 6] = [
            |m| m.kind = "add-on".into(),
            |m| m.format = 2,
            |m| m.version = "latest".into(),
            |m| m.payload.name = "../sidecar-update-x".into(),
            |m| m.payload.size = u64::MAX,
            |m| m.packages = vec!["--allow-unauthenticated".into()],
        ];
        for change in changes {
            let mut m = testing::manifest("v1.2.3");
            change(&mut m);
            let bytes = serde_json::to_vec(&m).unwrap();
            let sig = pair.sign(&bytes);
            assert!(verify(&bytes, sig.as_ref(), &key).is_err(), "{m:?}");
        }
    }

    #[test]
    fn checks_the_payload() {
        let dir = tempfile::tempdir().unwrap();
        let f = dir.path().join("p");
        let p = testing::manifest("v1.2.3").payload;
        std::fs::write(&f, "abc").unwrap();
        p.check(&f).unwrap();
        std::fs::write(&f, "abd").unwrap();
        assert!(p.check(&f).is_err());
        std::fs::write(&f, "ab").unwrap();
        assert!(p.check(&f).is_err());
    }

    #[test]
    fn reads_an_openssl_key() {
        let pem = "-----BEGIN PUBLIC KEY-----\n\
                   MCowBQYDK2VwAyEAGb9ECWmEzf6FQbrBZ9w7lshQhqowtrbLDFw4rXAxZuE=\n\
                   -----END PUBLIC KEY-----\n";
        assert_eq!(Key::from_pem(pem).unwrap().0[..2], [0x19, 0xbf]);
        assert!(Key::from_pem("no key yet").is_err());
    }

    #[test]
    fn the_card_script_has_the_same_key() {
        let script = include_str!("../../../deploy/update/update-card.sh");
        assert!(script.contains(&format!("RELEASE_KEY='{}'\n", RELEASE_KEY.trim_end())));
    }
}
