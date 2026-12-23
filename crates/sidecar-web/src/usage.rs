//! How busy the Sidecar is, for the usage card on Home: processor, memory, storage,
//! temperature and uptime.
//!
//! Read straight from `/proc` and `/sys`, which any user may read, so this needs no help from
//! the privileged helper. The processor figures are counters since boot, like the ones in
//! [`crate::traffic`]: the browser samples them and works out the load from the difference.

use std::path::Path;

use serde::Serialize;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Cpu {
    /// Time since boot spent working, over all cores, in clock ticks.
    pub busy: u64,
    /// Time since boot, over all cores, in clock ticks.
    pub total: u64,
}

/// Bytes that are in use, and how many there are.
#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Amount {
    pub used: u64,
    pub total: u64,
}

/// Anything this machine doesn't report is null.
#[derive(Debug, Serialize)]
pub struct Usage {
    pub cpu: Option<Cpu>,
    pub memory: Option<Amount>,
    /// The file system holding the owner's files.
    pub storage: Option<Amount>,
    pub temperature_c: Option<f64>,
    pub uptime_secs: Option<u64>,
}

/// `storage` is the free and total bytes from [`crate::files::Files::disk_space`].
pub fn read(storage: Option<(u64, u64)>) -> Usage {
    let text = |p: &str| std::fs::read_to_string(p).unwrap_or_default();
    Usage {
        cpu: parse_cpu(&text("/proc/stat")),
        memory: parse_memory(&text("/proc/meminfo")),
        storage: storage.map(|(free, total)| Amount {
            used: total.saturating_sub(free),
            total,
        }),
        temperature_c: temperature(Path::new("/sys/class/thermal")),
        uptime_secs: parse_uptime(&text("/proc/uptime")),
    }
}

/// The first line of `/proc/stat`: `cpu user nice system idle iowait irq softirq steal …`.
/// The guest fields after `steal` are already counted in user and nice.
fn parse_cpu(text: &str) -> Option<Cpu> {
    let f: Vec<u64> = text
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .take(8)
        .map(|x| x.parse().ok())
        .collect::<Option<_>>()?;
    let idle = f.get(3)? + f.get(4)?;
    let total: u64 = f.iter().sum();
    Some(Cpu {
        busy: total - idle,
        total,
    })
}

/// Memory in use is what programs couldn't get if they asked: caches count as free.
fn parse_memory(text: &str) -> Option<Amount> {
    let kb = |key: &str| -> Option<u64> {
        text.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix(':'))?
            .split_whitespace()
            .next()?
            .parse()
            .ok()
    };
    let total = kb("MemTotal")? * 1024;
    Some(Amount {
        used: total.saturating_sub(kb("MemAvailable")? * 1024),
        total,
    })
}

fn parse_uptime(text: &str) -> Option<u64> {
    let secs: f64 = text.split_whitespace().next()?.parse().ok()?;
    Some(secs as u64)
}

/// The processor's temperature. The Pi calls its sensor `cpu-thermal`; other machines have
/// several zones (battery, Wi-Fi, …), so only a zone that names the processor counts.
fn temperature(thermal: &Path) -> Option<f64> {
    std::fs::read_dir(thermal).ok()?.flatten().find_map(|zone| {
        let read = |f: &str| std::fs::read_to_string(zone.path().join(f)).ok();
        let kind = read("type")?;
        if !kind.contains("cpu") && kind.trim() != "x86_pkg_temp" {
            return None;
        }
        let millis: f64 = read("temp")?.trim().parse().ok()?;
        Some(millis / 1000.0)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_cpu_counters() {
        let text = "cpu  100 5 45 800 50 0 10 0 30 0\ncpu0 1 1 1 1 1 1 1 1 1 1\n";
        assert_eq!(
            parse_cpu(text),
            Some(Cpu {
                busy: 160,
                total: 1010
            })
        );
        assert_eq!(parse_cpu(""), None);
        assert_eq!(parse_cpu("cpu  1 2 x 4 5\n"), None);
        assert_eq!(parse_cpu("cpu  1 2\n"), None);
    }

    #[test]
    fn memory_counts_caches_as_free() {
        let text = "MemTotal:        4000 kB\nMemFree:          200 kB\nMemAvailable:    3000 kB\nCached:          2500 kB\n";
        assert_eq!(
            parse_memory(text),
            Some(Amount {
                used: 1000 * 1024,
                total: 4000 * 1024
            })
        );
        assert_eq!(parse_memory("MemTotal: 4000 kB\n"), None);
    }

    #[test]
    fn parses_uptime() {
        assert_eq!(parse_uptime("93784.55 300000.10\n"), Some(93784));
        assert_eq!(parse_uptime(""), None);
    }

    #[test]
    fn temperature_comes_from_the_processor_zone() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(temperature(&tmp.path().join("missing")), None);
        let zone = |name: &str, kind: &str, temp: &str| {
            let d = tmp.path().join(name);
            std::fs::create_dir(&d).unwrap();
            std::fs::write(d.join("type"), kind).unwrap();
            std::fs::write(d.join("temp"), temp).unwrap();
        };
        zone("thermal_zone0", "iwlwifi_1\n", "30000\n");
        assert_eq!(temperature(tmp.path()), None);
        zone("thermal_zone1", "cpu-thermal\n", "51608\n");
        assert_eq!(temperature(tmp.path()), Some(51.608));
    }
}
