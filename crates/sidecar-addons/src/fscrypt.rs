//! Folder encryption with Linux's fscrypt (ext4), through its ioctls.
//!
//! Each add-on's folder gets a v2 policy tied to its own key. With the key in the kernel the
//! folder reads normally; without it names and contents are ciphertext. New folders use
//! Adiantum, made for CPUs without AES instructions like the Pi 4's, or AES where the kernel
//! has no Adiantum.

use std::fs::File;
use std::io;
use std::os::fd::AsRawFd;
use std::path::Path;

use anyhow::{bail, Context, Result};
use zeroize::Zeroize;

pub const KEY_LEN: usize = 64;
const ID_LEN: usize = 16;

// linux/fscrypt.h
const SET_POLICY: libc::c_ulong = 0x800c_6613;
const GET_POLICY_EX: libc::c_ulong = 0xc009_6616;
const ADD_KEY: libc::c_ulong = 0xc050_6617;
const REMOVE_KEY_ALL_USERS: libc::c_ulong = 0xc040_6619;
const KEY_SPEC_IDENTIFIER: u32 = 2;
const REMOVED_FILES_BUSY: u32 = 1;
const PAD_32: u8 = 3;
/// (contents, file names)
const ADIANTUM: (u8, u8) = (9, 9);
const AES_256: (u8, u8) = (1, 4);

pub type KeyId = [u8; ID_LEN];

#[repr(C)]
#[derive(Default, Clone, Copy)]
struct PolicyV2 {
    version: u8,
    contents: u8,
    names: u8,
    flags: u8,
    log2_data_unit_size: u8,
    reserved: [u8; 3],
    key_id: KeyId,
}

#[repr(C)]
struct GetPolicy {
    size: u64,
    policy: PolicyV2,
}

#[repr(C)]
struct KeySpec {
    kind: u32,
    reserved: u32,
    id: [u8; 32],
}

#[repr(C)]
struct AddKey {
    spec: KeySpec,
    raw_size: u32,
    key_id: u32,
    flags: u32,
    reserved: [u32; 7],
    raw: [u8; KEY_LEN],
}

#[repr(C)]
struct RemoveKey {
    spec: KeySpec,
    status: u32,
    reserved: [u32; 5],
}

fn ioctl<T>(dir: &Path, request: libc::c_ulong, arg: &mut T) -> io::Result<()> {
    let f = File::open(dir)?;
    // SAFETY: every caller passes the struct this request reads and writes (sizes are
    // encoded in the request number and checked by a test), and it outlives the call.
    let r = unsafe { libc::ioctl(f.as_raw_fd(), request as _, arg as *mut T) };
    if r == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

fn is_unsupported(e: &io::Error) -> bool {
    matches!(e.raw_os_error(), Some(libc::EOPNOTSUPP | libc::ENOTTY))
}

/// Puts `key` into the kernel for the file system holding `dir`. Harmless when it's there.
pub fn add_key(dir: &Path, key: &[u8; KEY_LEN]) -> io::Result<KeyId> {
    let mut arg = AddKey {
        spec: KeySpec {
            kind: KEY_SPEC_IDENTIFIER,
            reserved: 0,
            id: [0; 32],
        },
        raw_size: KEY_LEN as u32,
        key_id: 0,
        flags: 0,
        reserved: [0; 7],
        raw: *key,
    };
    let r = ioctl(dir, ADD_KEY, &mut arg);
    arg.raw.zeroize();
    r?;
    Ok(arg.spec.id[..ID_LEN].try_into().expect("16 bytes"))
}

/// The key a folder is encrypted with, or `None` for a plain folder.
pub fn key_of(dir: &Path) -> io::Result<Option<KeyId>> {
    let mut arg = GetPolicy {
        size: std::mem::size_of::<PolicyV2>() as u64,
        policy: PolicyV2::default(),
    };
    match ioctl(dir, GET_POLICY_EX, &mut arg) {
        Ok(()) => Ok(Some(arg.policy.key_id)),
        Err(e) if e.raw_os_error() == Some(libc::ENODATA) || is_unsupported(&e) => Ok(None),
        Err(e) => Err(e),
    }
}

/// Encrypts an empty folder with a key already added, and proves it can be written to.
/// `Ok(false)`: the file system doesn't have encryption switched on.
pub fn encrypt_empty(dir: &Path, key: KeyId) -> Result<bool> {
    for (contents, names) in [ADIANTUM, AES_256] {
        let mut policy = PolicyV2 {
            version: 2,
            contents,
            names,
            flags: PAD_32,
            key_id: key,
            ..Default::default()
        };
        match ioctl(dir, SET_POLICY, &mut policy) {
            Ok(()) => {}
            Err(e) if is_unsupported(&e) => return Ok(false),
            Err(e) if e.raw_os_error() == Some(libc::EINVAL) => continue,
            Err(e) => return Err(e).context("encrypting the add-on's folder"),
        }
        // The kernel only looks for the cipher on first use.
        let probe = dir.join("probe");
        match std::fs::write(&probe, b"x") {
            Ok(()) => {
                std::fs::remove_file(&probe)?;
                return Ok(true);
            }
            Err(e) if e.raw_os_error() == Some(libc::ENOPKG) => {
                // A folder's policy can't change: start over with a new one.
                let meta = std::fs::metadata(dir)?;
                std::fs::remove_dir(dir)?;
                std::fs::create_dir(dir)?;
                std::fs::set_permissions(dir, meta.permissions())?;
            }
            Err(e) => return Err(e).context("writing to the add-on's encrypted folder"),
        }
    }
    bail!("this Sidecar's kernel has no cipher for encrypted folders")
}

/// Takes the key a folder uses out of the kernel. `Ok(false)`: files are still open, so some
/// of it stays readable; call again once whatever holds them has stopped.
pub fn close(dir: &Path) -> io::Result<bool> {
    let Some(id) = key_of(dir)? else {
        return Ok(true);
    };
    let mut spec_id = [0u8; 32];
    spec_id[..ID_LEN].copy_from_slice(&id);
    let mut arg = RemoveKey {
        spec: KeySpec {
            kind: KEY_SPEC_IDENTIFIER,
            reserved: 0,
            id: spec_id,
        },
        status: 0,
        reserved: [0; 5],
    };
    // Asked through the folder above: holding `dir` itself open would count as "in use".
    let above = dir.parent().unwrap_or(dir);
    match ioctl(above, REMOVE_KEY_ALL_USERS, &mut arg) {
        Ok(()) => Ok(arg.status & REMOVED_FILES_BUSY == 0),
        // Not there: closed already.
        Err(e) if e.raw_os_error() == Some(libc::ENOKEY) => Ok(true),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn structs_match_the_kernel_headers() {
        let encoded = |request: libc::c_ulong| ((request >> 16) & 0x3fff) as usize;
        assert_eq!(encoded(ADD_KEY), size_of::<AddKey>() - KEY_LEN);
        assert_eq!(encoded(REMOVE_KEY_ALL_USERS), size_of::<RemoveKey>());
        // These two are declared with an older or smaller type in the header.
        assert_eq!(size_of::<PolicyV2>(), 24);
        assert_eq!(size_of::<GetPolicy>(), 32);
    }

    #[test]
    fn plain_folders_have_no_key() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(key_of(tmp.path()).unwrap(), None);
        assert!(close(tmp.path()).unwrap());
    }
}
