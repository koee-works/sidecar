//! USB drives for the Files page.
//!
//! What's plugged in comes from sysfs and udev's database (`/run/udev/data`), which already
//! holds each file system's type and label. Opening a drive starts
//! `sidecar-usb-drive@<id>.service`, which mounts it under
//! [`sidecar_proto::USB_DRIVES_DIR`]. A unit rather than a mount from here, because this
//! service has its own view of the file system: a mount made in it would stay invisible to
//! sidecar-web. systemd also stops the unit, and so unmounts, when the drive is unplugged.
//!
//! The disk Sidecar itself runs from may well be a USB SSD. A disk with anything mounted
//! outside our own directory, used as swap, or claimed by another layer (LUKS, LVM, RAID) is
//! never listed, and only listed drives can be opened.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use sidecar_proto::{is_usb_drive_id, UsbDrive, UsbDriveState, USB_DRIVES_DIR};

use crate::power;

/// Formats `sidecar-usb-drive` can open.
const READABLE: &[&str] = &["vfat", "exfat", "ntfs", "ext2", "ext3", "ext4"];

/// Partitions made for firmware or Windows itself, with nothing of the owner's: EFI system,
/// Microsoft reserved, Windows recovery.
const HOUSEKEEPING: &[&str] = &[
    "c12a7328-f81f-11d2-ba4b-00a0c93ec93b",
    "e3c9e316-0b5c-4db8-817d-f92df00215ae",
    "de94bba4-06d1-4d40-a16a-bfd50179d6ac",
];

/// A hard drive may have to spin up first.
const OPEN_LIMIT: Duration = Duration::from_secs(30);

/// A slow stick may still have a lot to write. Under the web app's 40 s wait for an answer.
const EJECT_LIMIT: Duration = Duration::from_secs(35);

/// Where the kernel and udev describe drives. Tests point it at a made-up machine.
struct System {
    block: PathBuf,
    udev: PathBuf,
    mountinfo: PathBuf,
    swaps: PathBuf,
}

impl Default for System {
    fn default() -> Self {
        System {
            block: "/sys/block".into(),
            udev: "/run/udev/data".into(),
            mountinfo: "/proc/self/mountinfo".into(),
            swaps: "/proc/swaps".into(),
        }
    }
}

pub fn list() -> Result<Vec<UsbDrive>> {
    System::default().drives()
}

pub async fn open(id: &str) -> Result<()> {
    let drive = list()?
        .into_iter()
        .find(|d| d.id == id)
        .context("that drive isn't plugged in any more")?;
    match drive.state {
        UsbDriveState::Open => return Ok(()),
        UsbDriveState::Ready => {}
        UsbDriveState::Encrypted => bail!("that drive is encrypted, and Sidecar can't unlock it"),
        UsbDriveState::Unsupported => {
            bail!(
                "Sidecar can't read that drive's format ({})",
                drive.filesystem
            )
        }
    }
    power::start_and_wait(&format!("sidecar-usb-drive@{id}.service"), OPEN_LIMIT)
        .await
        .context("the drive couldn't be opened. It may be damaged, or was unplugged")
}

/// Closes the drive `id` is on. All of it: the owner is about to pull out the whole stick, not
/// one partition.
pub async fn eject(id: &str) -> Result<()> {
    for d in list()? {
        if d.state == UsbDriveState::Open && disk_of(&d.id) == disk_of(id) {
            power::stop_and_wait(&format!("sidecar-usb-drive@{}.service", d.id), EJECT_LIMIT)
                .await
                .context("the drive couldn't be ejected, so leave it plugged in for now")?;
        }
    }
    Ok(())
}

/// `sda` for `sda1`.
fn disk_of(id: &str) -> &str {
    id.trim_end_matches(|c: char| c.is_ascii_digit())
}

impl System {
    fn drives(&self) -> Result<Vec<UsbDrive>> {
        let (open, in_use) = self.mounts()?;
        let mut out = Vec::new();
        for disk in fs::read_dir(&self.block).context("reading the list of drives")? {
            let disk = disk?;
            let name = disk.file_name().to_string_lossy().into_owned();
            if !is_usb_drive_id(&name) {
                continue;
            }
            // The link leads to the device's place on its bus.
            let Ok(dir) = fs::canonicalize(disk.path()) else {
                continue; // unplugged this instant
            };
            if !on_usb(&dir) {
                continue;
            }
            let mut volumes = vec![(name.clone(), dir.clone())];
            for part in fs::read_dir(&dir).into_iter().flatten().flatten() {
                let part_name = part.file_name().to_string_lossy().into_owned();
                if part.path().join("partition").exists() && is_usb_drive_id(&part_name) {
                    volumes.push((part_name, part.path()));
                }
            }
            if volumes.iter().any(|(n, d)| {
                in_use.contains(n) || in_use.contains(&read(d, "dev")) || has_holders(d)
            }) {
                continue;
            }
            let model = model(&dir);
            for (id, dir) in volumes {
                if let Some(d) = self.drive(id, &dir, &model, &open) {
                    out.push(d);
                }
            }
        }
        out.sort_by(|a, b| (a.id.len(), &a.id).cmp(&(b.id.len(), &b.id)));
        Ok(out)
    }

    /// `None` when there's nothing for the owner in it: no media, no file system, or a
    /// partition the computer keeps for itself.
    fn drive(
        &self,
        id: String,
        dir: &Path,
        model: &Option<String>,
        open: &HashSet<String>,
    ) -> Option<UsbDrive> {
        let size_bytes = read(dir, "size").parse::<u64>().ok()? * 512;
        let dev = read(dir, "dev");
        let db = fs::read_to_string(self.udev.join(format!("b{dev}"))).ok()?;
        let props: HashMap<&str, &str> = db
            .lines()
            .filter_map(|l| l.strip_prefix("E:")?.split_once('='))
            .collect();
        let filesystem = props.get("ID_FS_TYPE")?.to_string();
        let part_type = props.get("ID_PART_ENTRY_TYPE").copied().unwrap_or("");
        if size_bytes == 0 || HOUSEKEEPING.contains(&part_type) {
            return None;
        }
        let state = match props.get("ID_FS_USAGE").copied() {
            _ if open.contains(&id) => UsbDriveState::Open,
            Some("crypto") => UsbDriveState::Encrypted,
            Some("filesystem") if READABLE.contains(&filesystem.as_str()) => UsbDriveState::Ready,
            Some("filesystem") => UsbDriveState::Unsupported,
            _ => return None, // swap, RAID members and the like
        };
        let label = props
            .get("ID_FS_LABEL_ENC")
            .map(|l| unescape(l))
            .filter(|l| !l.is_empty());
        Some(UsbDrive {
            id,
            label,
            model: model.clone(),
            size_bytes,
            filesystem,
            state,
        })
    }

    /// Ids open for Files, and what is in use for anything else (as `major:minor`, plus swap
    /// partitions by name).
    fn mounts(&self) -> Result<(HashSet<String>, HashSet<String>)> {
        let mut open = HashSet::new();
        let mut in_use = HashSet::new();
        let info = fs::read_to_string(&self.mountinfo).context("reading what is mounted")?;
        for line in info.lines() {
            // id parent major:minor root mount-point ...
            let mut f = line.split(' ').skip(2);
            let (Some(dev), Some(point)) = (f.next(), f.nth(1)) else {
                continue;
            };
            match Path::new(point).strip_prefix(USB_DRIVES_DIR) {
                Ok(id) => open.insert(id.to_string_lossy().into_owned()),
                Err(_) => in_use.insert(dev.to_string()),
            };
        }
        // No swap file at all is fine; it only adds drives to leave alone.
        for line in fs::read_to_string(&self.swaps).unwrap_or_default().lines() {
            if let Some(name) = line.split_whitespace().next() {
                in_use.insert(name.trim_start_matches("/dev/").to_string());
            }
        }
        Ok((open, in_use))
    }
}

fn read(dir: &Path, file: &str) -> String {
    fs::read_to_string(dir.join(file))
        .unwrap_or_default()
        .trim()
        .to_string()
}

fn on_usb(device: &Path) -> bool {
    device.iter().any(|c| {
        c.to_str()
            .and_then(|c| c.strip_prefix("usb"))
            .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn has_holders(dir: &Path) -> bool {
    fs::read_dir(dir.join("holders")).is_ok_and(|mut d| d.next().is_some())
}

fn model(disk: &Path) -> Option<String> {
    let words = format!(
        "{} {}",
        read(disk, "device/vendor"),
        read(disk, "device/model")
    );
    let words: Vec<&str> = words.split_whitespace().collect();
    (!words.is_empty()).then(|| words.join(" "))
}

/// udev writes awkward bytes in labels as `\x20`.
fn unescape(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        let byte = (b[i] == b'\\' && b.get(i + 1) == Some(&b'x'))
            .then(|| s.get(i + 2..i + 4))
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        out.push(byte.unwrap_or(b[i]));
        i += if byte.is_some() { 4 } else { 1 };
    }
    String::from_utf8_lossy(&out)
        .chars()
        .filter(|c| !c.is_control())
        .collect::<String>()
        .trim()
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A made-up machine: its SD card isn't on USB, everything else is added by the test.
    struct Machine {
        tmp: tempfile::TempDir,
        mounts: String,
    }

    impl Machine {
        fn new() -> Self {
            let tmp = tempfile::tempdir().unwrap();
            for d in ["block", "udev"] {
                fs::create_dir(tmp.path().join(d)).unwrap();
            }
            Machine {
                tmp,
                mounts: "22 1 179:2 / / rw shared:1 - ext4 /dev/root rw\n".into(),
            }
        }

        fn disk(&self, name: &str, bus: &str) -> PathBuf {
            let dir = self.tmp.path().join(format!("devices/{bus}/block/{name}"));
            fs::create_dir_all(dir.join("device")).unwrap();
            fs::write(dir.join("device/vendor"), "SanDisk \n").unwrap();
            fs::write(dir.join("device/model"), "Ultra           \n").unwrap();
            fs::write(dir.join("dev"), "8:0\n").unwrap();
            fs::write(dir.join("size"), "2000000\n").unwrap();
            std::os::unix::fs::symlink(&dir, self.tmp.path().join("block").join(name)).unwrap();
            dir
        }

        fn partition(&self, disk: &Path, name: &str, dev: &str, props: &[&str]) -> PathBuf {
            let dir = disk.join(name);
            fs::create_dir_all(dir.join("holders")).unwrap();
            fs::write(dir.join("partition"), "1\n").unwrap();
            fs::write(dir.join("dev"), format!("{dev}\n")).unwrap();
            fs::write(dir.join("size"), "1000000\n").unwrap();
            self.udev(dev, props);
            dir
        }

        fn udev(&self, dev: &str, props: &[&str]) {
            let db: String = props.iter().map(|p| format!("E:{p}\n")).collect();
            fs::write(
                self.tmp.path().join(format!("udev/b{dev}")),
                format!("S:disk/by-label/x\nI:123\n{db}G:systemd\n"),
            )
            .unwrap();
        }

        fn drives(&self) -> Vec<UsbDrive> {
            let p = self.tmp.path();
            fs::write(p.join("mountinfo"), &self.mounts).unwrap();
            System {
                block: p.join("block"),
                udev: p.join("udev"),
                mountinfo: p.join("mountinfo"),
                swaps: p.join("swaps"),
            }
            .drives()
            .unwrap()
        }
    }

    const USB: &str = "platform/scb/fd500000.pcie/usb2/2-1/2-1:1.0/host0";
    const FAT: &[&str] = &[
        "ID_FS_USAGE=filesystem",
        "ID_FS_TYPE=vfat",
        r"ID_FS_LABEL_ENC=MY\x20STICK",
    ];

    #[test]
    fn lists_a_stick() {
        let mut m = Machine::new();
        let disk = m.disk("sda", USB);
        m.partition(&disk, "sda1", "8:1", FAT);
        let want = UsbDrive {
            id: "sda1".into(),
            label: Some("MY STICK".into()),
            model: Some("SanDisk Ultra".into()),
            size_bytes: 512_000_000,
            filesystem: "vfat".into(),
            state: UsbDriveState::Ready,
        };
        assert_eq!(m.drives(), std::slice::from_ref(&want));
        m.mounts += "90 22 8:1 / /run/sidecar-usb/sda1 ro - vfat /dev/sda1 ro\n";
        let open = UsbDrive {
            state: UsbDriveState::Open,
            ..want
        };
        assert_eq!(m.drives(), [open]);
    }

    #[test]
    fn lists_a_stick_without_partitions() {
        let m = Machine::new();
        m.disk("sda", USB);
        assert_eq!(m.drives(), [], "udev hasn't looked at it yet");
        m.udev("8:0", FAT);
        assert_eq!(m.drives()[0].id, "sda");
    }

    #[test]
    fn never_lists_the_disk_sidecar_runs_from() {
        // Booted from a USB SSD, whose other partition isn't mounted.
        let mut m = Machine::new();
        let disk = m.disk("sda", USB);
        m.partition(&disk, "sda1", "8:1", FAT);
        let root = m.partition(
            &disk,
            "sda2",
            "8:2",
            &["ID_FS_USAGE=filesystem", "ID_FS_TYPE=ext4"],
        );
        assert_eq!(m.drives().len(), 2);

        m.mounts = "22 1 8:2 / / rw shared:1 - ext4 /dev/root rw\n".into();
        assert_eq!(m.drives(), []);

        // Encrypted root: the partition is held by the mapper instead of mounted.
        m.mounts = "22 1 254:0 / / rw shared:1 - ext4 /dev/mapper/root rw\n".into();
        fs::write(root.join("holders/dm-0"), "").unwrap();
        assert_eq!(m.drives(), []);
        fs::remove_file(root.join("holders/dm-0")).unwrap();

        fs::write(
            m.tmp.path().join("swaps"),
            "Filename Type Size Used Priority\n/dev/sda2 partition 1 0 -2\n",
        )
        .unwrap();
        assert_eq!(m.drives(), []);
    }

    #[test]
    fn leaves_out_other_buses_and_housekeeping() {
        let m = Machine::new();
        let sata = m.disk("sda", "pci0000:00/ata1/host0");
        m.partition(&sata, "sda1", "8:1", FAT);
        let usb = m.disk("sdb", USB);
        fs::write(usb.join("dev"), "8:16").unwrap();
        let efi = [
            FAT,
            &["ID_PART_ENTRY_TYPE=c12a7328-f81f-11d2-ba4b-00a0c93ec93b"],
        ]
        .concat();
        m.partition(&usb, "sdb1", "8:17", &efi);
        m.partition(
            &usb,
            "sdb2",
            "8:18",
            &["ID_FS_USAGE=other", "ID_FS_TYPE=swap"],
        );
        m.partition(&usb, "sdb3", "8:19", &["ID_PART_ENTRY_NUMBER=3"]);
        assert_eq!(m.drives(), []);
    }

    #[test]
    fn says_what_it_cannot_open() {
        let m = Machine::new();
        let disk = m.disk("sda", USB);
        for (n, usage, fs, state) in [
            (1, "crypto", "BitLocker", UsbDriveState::Encrypted),
            (2, "crypto", "crypto_LUKS", UsbDriveState::Encrypted),
            (3, "filesystem", "apfs", UsbDriveState::Unsupported),
            (10, "filesystem", "ntfs", UsbDriveState::Ready),
        ] {
            let props = [format!("ID_FS_USAGE={usage}"), format!("ID_FS_TYPE={fs}")];
            m.partition(
                &disk,
                &format!("sda{n}"),
                &format!("8:{n}"),
                &[&props[0], &props[1]],
            );
            let last = m.drives().pop().unwrap();
            assert_eq!((last.filesystem.as_str(), last.state), (fs, state));
            assert_eq!(last.id, format!("sda{n}"));
        }
    }

    #[test]
    fn partitions_belong_to_their_disk() {
        assert_eq!(disk_of("sda12"), "sda");
        assert_eq!(disk_of("sdab"), "sdab");
        assert_ne!(disk_of("sda1"), disk_of("sdab1"));
    }

    #[test]
    fn labels() {
        assert_eq!(unescape(r"MY\x20STICK"), "MY STICK");
        assert_eq!(unescape(r"caf\xc3\xa9"), "café");
        assert_eq!(unescape(r"a\x0ab\x"), r"ab\x");
        assert_eq!(unescape("é\\xé"), "é\\xé");
    }
}
