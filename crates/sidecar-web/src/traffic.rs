//! Byte counters per network interface, for the status bar's live speeds.
//!
//! Read straight from `/proc/net/dev`, which any user may read, so this needs no help from
//! the privileged helper. The browser samples it every couple of seconds and works out the
//! rate from the difference.

use serde::Serialize;

#[derive(Debug, Serialize, PartialEq, Eq)]
pub struct Counters {
    pub name: String,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
}

#[derive(Debug, Serialize)]
pub struct Traffic {
    /// Milliseconds since the Unix epoch when the counters were read.
    pub at_ms: u64,
    pub interfaces: Vec<Counters>,
}

pub fn read() -> std::io::Result<Traffic> {
    let text = std::fs::read_to_string("/proc/net/dev")?;
    let at_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0);
    Ok(Traffic {
        at_ms,
        interfaces: parse(&text),
    })
}

/// Parses `/proc/net/dev`: two header lines, then `name: rx_bytes … (8 fields) tx_bytes …`.
/// Skips loopback.
pub fn parse(text: &str) -> Vec<Counters> {
    text.lines()
        .skip(2)
        .filter_map(|line| {
            let (name, rest) = line.split_once(':')?;
            let name = name.trim();
            if name == "lo" || name.is_empty() {
                return None;
            }
            let f: Vec<u64> = rest
                .split_whitespace()
                .map(|x| x.parse().ok())
                .collect::<Option<_>>()?;
            Some(Counters {
                name: name.to_string(),
                rx_bytes: *f.first()?,
                tx_bytes: *f.get(8)?,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_net_dev() {
        let text = "Inter-|   Receive                                                |  Transmit
 face |bytes    packets errs drop fifo frame compressed multicast|bytes    packets errs drop fifo colls carrier compressed
    lo:    1000      10    0    0    0     0          0         0     1000      10    0    0    0     0       0          0
 wlan0: 123456789  98765    0    0    0     0          0         0 23456789   54321    0    0    0     0       0          0
  usb0:      42       1    0    0    0     0          0         0       17       1    0    0    0     0       0          0
";
        assert_eq!(
            parse(text),
            vec![
                Counters {
                    name: "wlan0".into(),
                    rx_bytes: 123456789,
                    tx_bytes: 23456789
                },
                Counters {
                    name: "usb0".into(),
                    rx_bytes: 42,
                    tx_bytes: 17
                },
            ]
        );
    }

    #[test]
    fn ignores_garbage() {
        assert!(parse("a\nb\nwlan0: nope\n").is_empty());
    }
}
