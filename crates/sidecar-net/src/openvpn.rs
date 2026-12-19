//! OpenVPN client configs (`.ovpn`) turned into NetworkManager `openvpn` VPN settings.
//!
//! Sidecar does its own import instead of running `nmcli connection import`: the helper runs
//! no programs, and the importer must refuse anything that would execute code. The result
//! is the `vpn.data` map NetworkManager-openvpn understands, plus the inline certificates and
//! keys, which the helper writes to root-only files and references by path.
//!
//! Refused: script and plugin hooks (`up`, `down`, `script-security`, `plugin`, ...), paths to
//! files on disk (certificates must be inline, as provider downloads usually are), and
//! `route` lines that would cover the USB link to the host. Options NetworkManager has no
//! equivalent for are skipped and listed in [`OpenVpnConfig::ignored`].

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use crate::cidr::Cidr;
use crate::vpn::WgError as ImportError;

pub const NM_SERVICE_TYPE: &str = "org.freedesktop.NetworkManager.openvpn";

/// Directives that run programs, load code, or touch files and processes on the Pi.
const REFUSED: &[&str] = &[
    "up",
    "down",
    "route-up",
    "route-pre-down",
    "ipchange",
    "script-security",
    "plugin",
    "client-connect",
    "client-disconnect",
    "learn-address",
    "tls-verify",
    "auth-user-pass-verify",
    "iproute",
    "management",
    "management-client",
    "management-query-passwords",
    "config",
    "cd",
    "chroot",
    "daemon",
    "log",
    "log-append",
    "status",
    "writepid",
    "user",
    "group",
    "askpass",
    "tmp-dir",
    "setenv",
    "dev-node",
    "lladdr",
    "mktun",
];

/// Harmless options NetworkManager handles itself or that don't apply.
const SKIP_QUIETLY: &[&str] = &[
    "client",
    "tls-client",
    "pull",
    "nobind",
    "persist-key",
    "persist-tun",
    "resolv-retry",
    "verb",
    "mute",
    "mute-replay-warnings",
    "auth-nocache",
    "explicit-exit-notify",
    "block-outside-dns",
    "route-delay",
    "sndbuf",
    "rcvbuf",
    "fast-io",
    "server-poll-timeout",
    "auth-retry",
    "push-peer-info",
    "redirect-private",
    "setenv-safe",
    "pull-filter",
];

/// Inline blocks and the `vpn.data` key each becomes.
const BLOBS: &[(&str, &str)] = &[
    ("ca", "ca"),
    ("cert", "cert"),
    ("key", "key"),
    ("tls-auth", "ta"),
    ("tls-crypt", "tls-crypt"),
    ("tls-crypt-v2", "tls-crypt-v2"),
    ("secret", "static-key"),
    ("extra-certs", "extra-certs"),
];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Blob {
    /// The `vpn.data` key that points at the file.
    pub data_key: &'static str,
    /// File name to write it under, inside the profile's own directory.
    pub file_name: String,
    pub contents: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct OpenVpnConfig {
    /// `vpn.data` items, except file paths (the helper adds those for each blob).
    pub data: BTreeMap<String, String>,
    pub blobs: Vec<Blob>,
    /// `auth-user-pass`: a username and password are needed.
    pub needs_password: bool,
    /// `redirect-gateway` in the file. The server may also push it, which can't be seen here.
    pub full_tunnel: bool,
    /// IPv4 routes from `route` lines.
    pub routes: Vec<Cidr>,
    /// `route-nopull`: ignore routes the server pushes.
    pub ignore_pushed_routes: bool,
    /// Options skipped because NetworkManager has no equivalent.
    pub ignored: Vec<String>,
}

fn err(line: usize, message: impl Into<String>) -> ImportError {
    ImportError {
        line: Some(line),
        message: message.into(),
    }
}

fn fail(message: impl Into<String>) -> ImportError {
    ImportError {
        line: None,
        message: message.into(),
    }
}

/// Splits a line into words, honouring double quotes.
fn words(line: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut has = false;
    for c in line.chars() {
        match c {
            '"' => {
                quoted = !quoted;
                has = true;
            }
            c if c.is_whitespace() && !quoted => {
                if has {
                    out.push(std::mem::take(&mut cur));
                    has = false;
                }
            }
            c => {
                cur.push(c);
                has = true;
            }
        }
    }
    if has {
        out.push(cur);
    }
    out
}

fn safe_value(line: usize, v: &str) -> Result<(), ImportError> {
    if v.chars().any(|c| c.is_control()) || v.len() > 256 {
        return Err(err(
            line,
            "value contains control characters or is too long",
        ));
    }
    Ok(())
}

fn safe_host(line: usize, h: &str) -> Result<(), ImportError> {
    if h.is_empty()
        || !h
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || ".-:_".contains(c))
    {
        return Err(err(line, format!("'{h}' is not a valid server name")));
    }
    Ok(())
}

fn parse_port(line: usize, p: &str) -> Result<u16, ImportError> {
    p.parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(|| err(line, format!("'{p}' is not a valid port")))
}

pub fn parse_openvpn(text: &str, protected: &[Cidr]) -> Result<OpenVpnConfig, ImportError> {
    let mut cfg = OpenVpnConfig::default();
    let mut remotes: Vec<(String, Option<u16>, Option<String>)> = Vec::new();
    let mut default_port: Option<u16> = None;
    let mut default_proto: Option<String> = None;
    let mut have_client = false;
    let mut key_direction: Option<String> = None;
    let mut tls_auth_direction: Option<String> = None;

    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let n = i + 1;
        let raw = lines[i].trim();
        i += 1;
        if raw.is_empty() || raw.starts_with('#') || raw.starts_with(';') {
            continue;
        }

        // Inline block: <ca> ... </ca>
        if let Some(tag) = raw.strip_prefix('<').and_then(|r| r.strip_suffix('>')) {
            if tag.starts_with('/') {
                return Err(err(n, format!("unexpected <{tag}>")));
            }
            let Some(&(_, data_key)) = BLOBS.iter().find(|(t, _)| *t == tag) else {
                return Err(err(n, format!("unsupported inline block <{tag}>")));
            };
            let close = format!("</{tag}>");
            let start = i;
            while i < lines.len() && lines[i].trim() != close {
                i += 1;
            }
            if i == lines.len() {
                return Err(err(n, format!("<{tag}> is never closed")));
            }
            let mut contents = lines[start..i].join("\n");
            contents.push('\n');
            i += 1;
            if contents.trim().is_empty() {
                return Err(err(n, format!("<{tag}> is empty")));
            }
            if cfg.blobs.iter().any(|b| b.data_key == data_key) {
                return Err(err(n, format!("<{tag}> appears twice")));
            }
            cfg.blobs.push(Blob {
                data_key,
                file_name: format!("{tag}.pem"),
                contents,
            });
            continue;
        }

        let w = words(raw.trim_start_matches("--"));
        let key = w[0].to_ascii_lowercase();
        let args = &w[1..];
        for a in args {
            safe_value(n, a)?;
        }
        if REFUSED.contains(&key.as_str()) {
            return Err(err(
                n,
                format!("'{key}' is not allowed: Sidecar never runs commands or touches files from a VPN config"),
            ));
        }
        let arg = |k: usize| args.get(k).map(String::as_str);
        let need = |k: usize| -> Result<&str, ImportError> {
            args.get(k)
                .map(String::as_str)
                .ok_or_else(|| err(n, format!("'{key}' needs a value")))
        };
        match key.as_str() {
            "client" | "tls-client" => {
                have_client = true;
            }
            k if SKIP_QUIETLY.contains(&k) => {}
            "dev" => {
                let d = need(0)?;
                let ty = if d.starts_with("tap") { "tap" } else { "tun" };
                cfg.data.insert("dev-type".into(), ty.into());
            }
            "dev-type" => {
                let d = need(0)?;
                if d != "tun" && d != "tap" {
                    return Err(err(n, "dev-type must be tun or tap"));
                }
                cfg.data.insert("dev-type".into(), d.into());
            }
            "proto" => default_proto = Some(proto(n, need(0)?)?),
            "port" | "rport" => default_port = Some(parse_port(n, need(0)?)?),
            "remote" => {
                let host = need(0)?;
                safe_host(n, host)?;
                let port = arg(1).map(|p| parse_port(n, p)).transpose()?;
                let pr = arg(2).map(|p| proto(n, p)).transpose()?;
                remotes.push((host.to_string(), port, pr));
            }
            "remote-random" => {
                cfg.data.insert("remote-random".into(), "yes".into());
            }
            "float" => {
                cfg.data.insert("float".into(), "yes".into());
            }
            "auth-user-pass" => {
                if arg(0).is_some() {
                    return Err(err(
                        n,
                        "auth-user-pass must not name a file; enter the username and password instead",
                    ));
                }
                cfg.needs_password = true;
            }
            "ca" | "cert" | "key" | "tls-auth" | "tls-crypt" | "tls-crypt-v2" | "secret"
            | "pkcs12" | "extra-certs" | "crl-verify" => {
                let v = need(0)?;
                if v == "[inline]" {
                    if key == "tls-auth" {
                        tls_auth_direction = arg(1).map(str::to_owned);
                    }
                } else {
                    return Err(err(
                        n,
                        format!(
                            "'{key} {v}' points at a file on disk. Paste a config with the {key} \
                             inline (<{key}>...</{key}>), as VPN providers' downloads have."
                        ),
                    ));
                }
            }
            "key-direction" => {
                let d = need(0)?;
                if d != "0" && d != "1" {
                    return Err(err(n, "key-direction must be 0 or 1"));
                }
                key_direction = Some(d.into());
            }
            "cipher"
            | "data-ciphers"
            | "data-ciphers-fallback"
            | "auth"
            | "tls-cipher"
            | "tls-version-min"
            | "tls-version-max"
            | "compress" => {
                let v = args.join(" ");
                let nm_key = key.clone();
                cfg.data
                    .insert(nm_key, if v.is_empty() { "yes".into() } else { v });
            }
            "comp-lzo" => {
                cfg.data
                    .insert("comp-lzo".into(), arg(0).unwrap_or("adaptive").into());
            }
            "remote-cert-tls" => {
                let v = need(0)?;
                if v != "server" && v != "client" {
                    return Err(err(n, "remote-cert-tls must be server or client"));
                }
                cfg.data.insert("remote-cert-tls".into(), v.into());
            }
            "verify-x509-name" => {
                let name = need(0)?;
                let ty = arg(1).unwrap_or("subject");
                if !["subject", "name", "name-prefix"].contains(&ty) {
                    return Err(err(n, "invalid verify-x509-name type"));
                }
                cfg.data
                    .insert("verify-x509-name".into(), format!("{ty}:{name}"));
            }
            "tun-mtu" => num(&mut cfg, n, "tunnel-mtu", need(0)?)?,
            "mssfix" => num(&mut cfg, n, "mssfix", arg(0).unwrap_or("1450"))?,
            "fragment" => num(&mut cfg, n, "fragment-size", need(0)?)?,
            "reneg-sec" => num(&mut cfg, n, "reneg-seconds", need(0)?)?,
            "ping" => num(&mut cfg, n, "ping", need(0)?)?,
            "ping-restart" => num(&mut cfg, n, "ping-restart", need(0)?)?,
            "ping-exit" => num(&mut cfg, n, "ping-exit", need(0)?)?,
            "connect-timeout" | "server-poll-timeout-nm" => {
                num(&mut cfg, n, "connect-timeout", need(0)?)?
            }
            "redirect-gateway" => cfg.full_tunnel = true,
            "route-nopull" => cfg.ignore_pushed_routes = true,
            "route" => {
                let net = need(0)?;
                if net == "vpn_gateway" || net == "net_gateway" || net == "remote_host" {
                    cfg.ignored.push(format!("route {net}"));
                    continue;
                }
                let net: Ipv4Addr = net
                    .parse()
                    .map_err(|_| err(n, "route needs an IPv4 network (names aren't supported)"))?;
                let mask: Ipv4Addr = arg(1)
                    .unwrap_or("255.255.255.255")
                    .parse()
                    .map_err(|_| err(n, "route has an invalid netmask"))?;
                let bits = u32::from(mask);
                if bits.leading_ones() + bits.trailing_zeros() != 32 {
                    return Err(err(n, "route has an invalid netmask"));
                }
                let prefix = bits.leading_ones() as u8;
                let c = Cidr::new(net.into(), prefix).unwrap();
                if prefix == 0 {
                    cfg.full_tunnel = true;
                    continue;
                }
                if let Some(p) = protected.iter().find(|p| c.overlaps(p)) {
                    return Err(err(
                        n,
                        format!(
                            "route {c} overlaps the USB link to the host ({p}); the dashboard \
                             would become unreachable"
                        ),
                    ));
                }
                cfg.routes.push(c);
            }
            other => cfg.ignored.push(other.to_string()),
        }
    }

    if !have_client && !cfg.blobs.iter().any(|b| b.data_key == "static-key") {
        return Err(fail(
            "this isn't an OpenVPN client config (no 'client' line); server configs aren't supported",
        ));
    }
    if remotes.is_empty() {
        return Err(fail("the config has no 'remote' server"));
    }
    let has = |k: &str| cfg.blobs.iter().any(|b| b.data_key == k);
    if !has("ca") && !has("static-key") {
        return Err(fail("the config has no <ca> certificate inline"));
    }
    if has("cert") != has("key") {
        return Err(fail("<cert> and <key> must both be present, or neither"));
    }

    let remote = remotes
        .iter()
        .map(|(h, p, pr)| {
            let host = if h.contains(':') {
                format!("[{h}]")
            } else {
                h.clone()
            };
            let port = p.or(default_port).unwrap_or(1194);
            let pr = pr.clone().or(default_proto.clone()).unwrap_or("udp".into());
            format!("{host}:{port}:{pr}")
        })
        .collect::<Vec<_>>()
        .join(", ");
    cfg.data.insert("remote".into(), remote);
    cfg.data
        .entry("dev-type".into())
        .or_insert_with(|| "tun".into());

    let connection_type = if has("static-key") {
        "static-key"
    } else if cfg.needs_password && has("cert") {
        "password-tls"
    } else if cfg.needs_password {
        "password"
    } else if has("cert") {
        "tls"
    } else {
        return Err(fail(
            "the config has neither a client certificate nor auth-user-pass, so it can't log in",
        ));
    };
    cfg.data
        .insert("connection-type".into(), connection_type.into());
    if let Some(d) = tls_auth_direction.or(key_direction.clone()) {
        if has("ta") {
            cfg.data.insert("ta-dir".into(), d);
        }
    }
    if let Some(d) = key_direction {
        if has("static-key") {
            cfg.data.insert("static-key-direction".into(), d);
        }
    }
    if cfg.needs_password {
        // Stored by NetworkManager (system-owned), so it connects without a prompt.
        cfg.data.insert("password-flags".into(), "0".into());
    }
    cfg.ignored.sort();
    cfg.ignored.dedup();
    Ok(cfg)
}

fn proto(line: usize, p: &str) -> Result<String, ImportError> {
    match p {
        "udp" | "udp4" | "udp6" | "tcp" | "tcp-client" | "tcp4" | "tcp6" | "tcp4-client"
        | "tcp6-client" => Ok(if p.starts_with("tcp") { "tcp" } else { "udp" }.into()),
        _ => Err(err(line, format!("'{p}' is not udp or tcp"))),
    }
}

fn num(cfg: &mut OpenVpnConfig, line: usize, nm_key: &str, v: &str) -> Result<(), ImportError> {
    v.parse::<u32>()
        .map_err(|_| err(line, format!("'{v}' is not a number")))?;
    cfg.data.insert(nm_key.into(), v.into());
    Ok(())
}

/// NetworkManager connection id for a Sidecar OpenVPN profile.
pub fn nm_connection_id(name: &str) -> String {
    format!("sidecar-ovpn-{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEM: &str = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";

    fn usb() -> Vec<Cidr> {
        vec!["10.12.194.0/28".parse().unwrap()]
    }

    fn provider_style(extra: &str) -> String {
        format!(
            "client\ndev tun\nproto udp\nremote vpn1.example.net 1194\nremote vpn2.example.net 443 tcp\n\
             remote-random\nresolv-retry infinite\nnobind\npersist-key\npersist-tun\n\
             remote-cert-tls server\ncipher AES-256-GCM\nauth SHA512\nverb 3\nauth-user-pass\n\
             key-direction 1\n{extra}\n<ca>\n{PEM}\n</ca>\n<tls-auth>\n-----BEGIN OpenVPN Static key V1-----\nab\n-----END OpenVPN Static key V1-----\n</tls-auth>\n"
        )
    }

    #[test]
    fn provider_config_with_password() {
        let c = parse_openvpn(&provider_style(""), &usb()).unwrap();
        assert_eq!(
            c.data["remote"],
            "vpn1.example.net:1194:udp, vpn2.example.net:443:tcp"
        );
        assert_eq!(c.data["connection-type"], "password");
        assert_eq!(c.data["remote-cert-tls"], "server");
        assert_eq!(c.data["cipher"], "AES-256-GCM");
        assert_eq!(c.data["ta-dir"], "1");
        assert_eq!(c.data["password-flags"], "0");
        assert_eq!(c.data["dev-type"], "tun");
        assert!(c.needs_password);
        let keys: Vec<_> = c.blobs.iter().map(|b| b.data_key).collect();
        assert_eq!(keys, vec!["ca", "ta"]);
        assert!(c.blobs[0]
            .contents
            .starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(!c.full_tunnel);
    }

    #[test]
    fn certificate_login_and_full_tunnel() {
        let text = format!(
            "client\nremote 203.0.113.5\nredirect-gateway def1\n<ca>\n{PEM}\n</ca>\n<cert>\n{PEM}\n</cert>\n<key>\nK\n</key>\n"
        );
        let c = parse_openvpn(&text, &usb()).unwrap();
        assert_eq!(c.data["connection-type"], "tls");
        assert_eq!(c.data["remote"], "203.0.113.5:1194:udp");
        assert!(c.full_tunnel);
    }

    #[test]
    fn refuses_scripts_and_files() {
        for bad in [
            "up /etc/openvpn/update-resolv-conf",
            "script-security 2",
            "plugin x.so",
            "setenv PATH /tmp",
        ] {
            let e = parse_openvpn(&provider_style(bad), &usb()).unwrap_err();
            assert!(e.message.contains("not allowed"), "{bad}: {e}");
        }
        let e = parse_openvpn(&provider_style("cert /home/me/client.crt"), &usb()).unwrap_err();
        assert!(e.message.contains("inline"), "{e}");
        let e = parse_openvpn(
            &provider_style("").replace("auth-user-pass", "auth-user-pass creds.txt"),
            &usb(),
        )
        .unwrap_err();
        assert!(e.message.contains("file"), "{e}");
    }

    #[test]
    fn refuses_routes_over_usb_and_keeps_others() {
        let e =
            parse_openvpn(&provider_style("route 10.12.194.0 255.255.255.0"), &usb()).unwrap_err();
        assert!(e.message.contains("USB link"), "{e}");
        let c = parse_openvpn(
            &provider_style("route 192.168.1.0 255.255.255.0\nroute-nopull"),
            &usb(),
        )
        .unwrap();
        assert_eq!(c.routes, vec!["192.168.1.0/24".parse().unwrap()]);
        assert!(c.ignore_pushed_routes);
        assert!(parse_openvpn(&provider_style("route 10.0.0.0 255.0.255.0"), &usb()).is_err());
    }

    #[test]
    fn requires_essentials() {
        let no_client = provider_style("").replace("client\n", "");
        assert!(parse_openvpn(&no_client, &usb())
            .unwrap_err()
            .message
            .contains("client"));
        let no_remote = provider_style("").replace(
            "remote vpn1.example.net 1194\nremote vpn2.example.net 443 tcp\n",
            "",
        );
        assert!(parse_openvpn(&no_remote, &usb())
            .unwrap_err()
            .message
            .contains("remote"));
        let unclosed = format!("client\nremote a.example\n<ca>\n{PEM}\n");
        assert!(parse_openvpn(&unclosed, &usb())
            .unwrap_err()
            .message
            .contains("never closed"));
        let no_login = format!("client\nremote a.example\n<ca>\n{PEM}\n</ca>\n");
        assert!(parse_openvpn(&no_login, &usb()).is_err());
        assert!(parse_openvpn(&provider_style("remote evil;rm 1194"), &usb()).is_err());
    }

    #[test]
    fn unknown_options_are_listed() {
        let c = parse_openvpn(
            &provider_style("ignore-unknown-option foo\nsomething-new 1"),
            &usb(),
        )
        .unwrap();
        assert_eq!(c.ignored, vec!["ignore-unknown-option", "something-new"]);
    }

    #[test]
    fn quoting() {
        assert_eq!(
            words(r#"verify-x509-name "C=US, CN=vpn" subject"#),
            vec!["verify-x509-name", "C=US, CN=vpn", "subject"]
        );
    }
}
