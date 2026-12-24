//! Turns a manifest into the configuration that boxes the add-on in: a systemd unit running a
//! Podman container, a Caddy site, and firewall rules. Pure text, so tests can read it.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use crate::manifest::{Manifest, Network};

/// Everything about an installed add-on that isn't in its manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    /// Number of the add-on on this Sidecar: picks its port and its range of user ids.
    pub slot: u32,
    /// Numeric id of its Linux account.
    pub uid: u32,
    pub state_dir: PathBuf,
    /// This Sidecar's domain.
    pub domain: String,
}

pub const MAX_SLOTS: u32 = 64;
const FIRST_PORT: u16 = 8200;
/// Far above what useradd hands out by default (100000 and up), so ranges never overlap.
const FIRST_SUBUID: u32 = 2_000_000;
pub const SUBUIDS: u32 = 65_536;

impl Place {
    /// Localhost port the page answers on, for Caddy.
    pub fn port(&self) -> u16 {
        FIRST_PORT + self.slot as u16
    }
    pub fn first_subuid(&self) -> u32 {
        FIRST_SUBUID + self.slot * SUBUIDS
    }
}

/// Where the browser finds the add-on's page, and the dashboard.
fn address(id: &str, domain: &str) -> String {
    format!("https://{id}.apps.{domain}")
}
fn dashboard(domain: &str) -> String {
    format!("https://sidecar.{domain}")
}

/// The add-on's Linux account.
pub fn user(id: &str) -> String {
    format!("sc-{id}")
}
pub fn unit(id: &str) -> String {
    format!("sidecar-addon-{id}.service")
}
pub fn container(id: &str) -> String {
    format!("sidecar-addon-{id}")
}
/// Home of the add-on's account: the downloaded image (public, so not encrypted).
pub fn home(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join("images").join(id)
}
/// The encrypted folder: `app` (the add-on's own data) and `folders/<name>`.
pub fn data(state_dir: &Path, id: &str) -> PathBuf {
    state_dir.join("data").join(id)
}
pub fn folder(state_dir: &Path, id: &str, name: &str) -> PathBuf {
    data(state_dir, id).join("folders").join(name)
}

/// Quotes one word of an `ExecStart=` line: systemd expands `%` and `$` even inside quotes.
fn quote(word: &str) -> String {
    let mut out = String::from("\"");
    for c in word.chars() {
        match c {
            '%' => out.push_str("%%"),
            '$' => out.push_str("$$"),
            '"' | '\\' => {
                out.push('\\');
                out.push(c);
            }
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// For every Podman call: there's no systemd session for an add-on's account to ask.
pub const PODMAN_FLAGS: &str = "--cgroup-manager=cgroupfs --log-level=error";

/// Podman's runtime folder under /run. The usual place for one, because Debian's AppArmor
/// profile for pasta (Podman's network program) allows no other.
pub fn runtime_dir(uid: u32) -> String {
    format!("user/{uid}")
}

/// Arguments after `podman` that start the container.
pub fn run_args(m: &Manifest, place: &Place, settings: &BTreeMap<String, String>) -> Vec<String> {
    let mut a: Vec<String> = [
        "run",
        "--detach",
        "--rm",
        "--replace",
        "--pull=never",
        // The unit's own cgroup holds the container, so systemd's limits cover all of it.
        "--cgroups=disabled",
        "--sdnotify=conmon",
        "--log-driver=passthrough",
        // Nothing writable but its data and a small scratch space, and no privileges at all.
        "--read-only",
        "--read-only-tmpfs=false",
        "--tmpfs=/tmp:rw,size=64m,nosuid,nodev,noexec",
        "--cap-drop=all",
        "--security-opt=no-new-privileges",
    ]
    .map(String::from)
    .to_vec();
    // The container's root unless the manifest names someone, whatever the image says. Outside,
    // that's `data_owner`.
    a.push(format!("--user={0}:{0}", m.user));
    a.push(format!("--name={}", container(&m.id)));
    a.push(format!("--hostname={}", m.id));
    // The firewall (below) decides what it can reach. `none` also gets a network with no way
    // out, so it stays shut in even without the firewall.
    a.push(match m.needs.network {
        Network::None => format!("--network={NO_WAY_OUT}"),
        Network::Internet | Network::Home => "--network=pasta".into(),
    });
    a.push(format!(
        "--publish=127.0.0.1:{}:{}",
        place.port(),
        m.page.port
    ));
    a.push(format!(
        "--volume={}:{}:rw,nosuid,nodev,noexec",
        data(&place.state_dir, &m.id).join("app").display(),
        m.data
    ));
    for f in &m.folders {
        a.push(format!(
            "--volume={}:{}:ro,nosuid,nodev,noexec",
            folder(&place.state_dir, &m.id, &f.name).display(),
            f.path
        ));
    }
    for (k, v) in &m.env {
        let v = v
            .replace("{address}", &address(&m.id, &place.domain))
            .replace("{dashboard}", &dashboard(&place.domain));
        a.push(format!("--env={k}={v}"));
    }
    for s in &m.settings {
        let value = settings
            .get(&s.key)
            .filter(|v| s.allows(v))
            .unwrap_or(&s.default);
        a.push(format!("--env={}={value}", s.env));
    }
    if m.start.is_some() {
        a.push("--entrypoint=/bin/sh".into());
    }
    a.push(m.image.clone());
    if let Some(script) = &m.start {
        a.extend(["-c".into(), script.clone()]);
    }
    a
}

/// Who the program is outside its container, and so the owner of its data: the add-on's own
/// account for the container's root, and one of that account's extra user ids for anyone else.
pub fn data_owner(m: &Manifest, place: &Place) -> u32 {
    match m.user {
        0 => place.uid,
        n => place.first_subuid() + u32::from(n) - 1,
    }
}

/// Podman network without a route out, created per account.
pub const NO_WAY_OUT: &str = "sidecar-closed";

/// The systemd unit, written to /run so nothing starts an add-on before the vault opens.
pub fn service(m: &Manifest, place: &Place, settings: &BTreeMap<String, String>) -> String {
    let user = user(&m.id);
    let home = home(&place.state_dir, &m.id);
    let args = run_args(m, place, settings)
        .iter()
        .map(|a| quote(a))
        .collect::<Vec<_>>()
        .join(" \\\n  ");
    let closed_network = if m.needs.network == Network::None {
        format!("ExecStartPre=/usr/bin/podman {PODMAN_FLAGS} network create --ignore --internal --disable-dns {NO_WAY_OUT}\n")
    } else {
        String::new()
    };
    format!(
        "# Written by sidecar-addons. Changes are lost.\n\
         [Unit]\n\
         Description=Sidecar add-on: {name}\n\
         StartLimitIntervalSec=300\n\
         StartLimitBurst=4\n\
         \n\
         [Service]\n\
         Type=notify\n\
         NotifyAccess=all\n\
         User={user}\n\
         Group={user}\n\
         WorkingDirectory={home}\n\
         RuntimeDirectory={runtime}\n\
         RuntimeDirectoryMode=0700\n\
         Environment=HOME={home} XDG_RUNTIME_DIR=/run/{runtime}\n\
         {closed_network}\
         ExecStart=/usr/bin/podman {PODMAN_FLAGS} {args}\n\
         ExecStop=-/usr/bin/podman {PODMAN_FLAGS} rm --force --ignore --time=15 {container}\n\
         ExecStopPost=-/usr/bin/podman {PODMAN_FLAGS} rm --force --ignore --time=1 {container}\n\
         KillMode=mixed\n\
         # Stopped on request, however the program inside took it.\n\
         SuccessExitStatus=2 130 137 143\n\
         TimeoutStartSec=120\n\
         TimeoutStopSec=40\n\
         Restart=on-failure\n\
         RestartSec=5\n\
         MemoryMax={memory}M\n\
         MemorySwapMax=0\n\
         TasksMax=256\n\
         CPUWeight=50\n\
         IOWeight=50\n\
         # Podman needs newuidmap (setuid) and mounts, so the unit itself can't be locked down\n\
         # further; the container is.\n\
         # (Not ProtectHome: that also hides /run/user, where Podman keeps its state.)\n\
         InaccessiblePaths=-/home -/root\n\
         ProtectClock=yes\n\
         ProtectKernelModules=yes\n",
        // A backslash at the end would join the next line.
        name = m.name.replace('\\', "").replace('%', "%%"),
        home = home.display(),
        runtime = runtime_dir(place.uid),
        container = container(&m.id),
        memory = m.needs.memory_mb,
    )
}

/// The add-on's own site: `<id>.apps.<domain>`, behind the same sign-in as the dashboard.
pub fn caddy_site(m: &Manifest, place: &Place) -> String {
    let domain = &place.domain;
    // The page's script runs in the owner's browser, which has internet. An add-on without
    // network may only load from and send to itself there too.
    let browser = match m.needs.network {
        Network::None => {
            "default-src 'self' 'unsafe-inline' 'unsafe-eval' data: blob:; form-action 'self'; "
        }
        Network::Internet | Network::Home => "",
    };
    format!(
        "# Written by sidecar-addons. Changes are lost.\n\
         {id}.apps.{domain} {{\n\
         \t# Pages of other add-ons share the sign-in: don't let them send anything here.\n\
         \t@foreign {{\n\
         \t\theader Origin *\n\
         \t\tnot header Origin {address}\n\
         \t\tnot header Sec-Fetch-Site same-origin\n\
         \t}}\n\
         \trespond @foreign \"Refused: this came from another site.\" 403\n\
         \t# Lets the dashboard see that the browser trusts this address, whatever the add-on's own\n\
         \t# headers say about other sites.\n\
         \trespond /.well-known/sidecar-ping 204\n\
         \tforward_auth 127.0.0.1:9091 {{\n\
         \t\turi /api/authz/forward-auth\n\
         \t\tcopy_headers Remote-User Remote-Groups Remote-Email Remote-Name\n\
         \t}}\n\
         \treverse_proxy 127.0.0.1:{port} {{\n\
         \t\t# The sign-in cookie also opens the dashboard: an add-on must never see it. (Not an\n\
         \t\t# empty replacement: Caddy 2.6 then overwrites the whole header.)\n\
         \t\theader_up Cookie \"authelia_session=[^;]*\" \"sidecar=1\"\n\
         \t\theader_up -Remote-Groups\n\
         \t\theader_up -Remote-Email\n\
         \t}}\n\
         \t# Only the dashboard and its own pages may show it in a frame.\n\
         \theader {{\n\
         \t\t-X-Frame-Options\n\
         \t\t+Content-Security-Policy \"{browser}frame-ancestors 'self' {dashboard}\"\n\
         \t\tReferrer-Policy no-referrer\n\
         \t\tdefer\n\
         \t}}\n\
         \thandle_errors {{\n\
         \t\theader Content-Type \"text/plain; charset=utf-8\"\n\
         \t\trespond \"{name} isn't running. Unlock your Sidecar's vault, then reload this page.\" 503\n\
         \t}}\n\
         }}\n",
        id = m.id,
        address = address(&m.id, domain),
        dashboard = dashboard(domain),
        port = place.port(),
        // Validated text without control characters; quotes would end the string.
        name = m.name.replace(['"', '\\', '{', '}'], ""),
    )
}

/// What one add-on's account may reach.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rule {
    pub id: String,
    pub uid: u32,
    /// Start of its container's user ids. None: it has no container.
    pub first_subuid: Option<u32>,
    pub network: Network,
}

/// Firewall rules for every add-on, by Linux account. Its own nftables table, beside
/// sidecar-helper's: a packet has to pass both, so the VPN kill switch still holds.
pub fn firewall(rules: &[Rule]) -> String {
    let mut out = String::from(
        "# Written by sidecar-addons.\n\
         table inet sidecar_addons\n\
         delete table inet sidecar_addons\n\
         table inet sidecar_addons {\n",
    );
    for r in rules {
        let chain = r.id.replace('-', "_");
        out.push_str(&format!(
            "  chain addon_{chain} {{\n    # Answers to the front door.\n    \
             ct state established,related accept\n"
        ));
        match r.network {
            Network::None => {}
            Network::Internet => out.push_str(
                "    meta l4proto { tcp, udp } th dport 53 accept\n    \
                 fib daddr type local counter reject\n    \
                 ip daddr { 0.0.0.0/8, 10.0.0.0/8, 100.64.0.0/10, 127.0.0.0/8, 169.254.0.0/16, \
                 172.16.0.0/12, 192.168.0.0/16, 224.0.0.0/3 } counter reject\n    \
                 ip6 daddr { ::1, fc00::/7, fe80::/10, ff00::/8 } counter reject\n    accept\n",
            ),
            Network::Home => out.push_str(
                "    meta l4proto { tcp, udp } th dport 53 accept\n    \
                 fib daddr type local counter reject\n    accept\n",
            ),
        }
        out.push_str("    counter reject\n  }\n");
    }
    out.push_str("  chain output {\n    type filter hook output priority filter; policy accept;\n");
    for r in rules {
        let inside = r.first_subuid.map_or(String::new(), |first| {
            format!(", {first}-{}", first + SUBUIDS - 1)
        });
        out.push_str(&format!(
            "    meta skuid {{ {}{inside} }} jump addon_{}\n",
            r.uid,
            r.id.replace('-', "_")
        ));
    }
    out.push_str("  }\n}\n");
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn place() -> Place {
        Place {
            slot: 1,
            uid: 990,
            state_dir: "/var/lib/sidecar-addons".into(),
            domain: "10.12.194.1.sslip.io".into(),
        }
    }

    fn music() -> Manifest {
        crate::catalog().remove(0)
    }

    #[test]
    fn quoting_stops_systemd_expansion() {
        assert_eq!(quote("a b"), "\"a b\"");
        assert_eq!(quote("a\n\tb"), "\"a\\n\\tb\"");
        assert_eq!(quote("100% $HOME \"x\\"), "\"100%% $$HOME \\\"x\\\\\"");
    }

    #[test]
    fn container_is_locked_down() {
        let args = run_args(&music(), &place(), &BTreeMap::new());
        for must in [
            "--read-only",
            "--cap-drop=all",
            "--security-opt=no-new-privileges",
            "--pull=never",
            "--network=sidecar-closed",
            "--publish=127.0.0.1:8201:4533",
            "--volume=/var/lib/sidecar-addons/data/music/folders/Music:/music:ro,nosuid,nodev,noexec",
            "--env=ND_SCANNER_SCHEDULE=@every 1h",
        ] {
            assert!(args.iter().any(|a| a == must), "missing {must}");
        }
        assert!(!args.iter().any(|a| a.contains("privileged")));
        // The image is last: anything after it would be a command for the container.
        assert!(args.last().unwrap().contains("@sha256:"));
    }

    #[test]
    fn a_start_script_changes_nothing_about_the_box() {
        let mut m = music();
        m.user = 100;
        m.start = Some("cd /app\nexec app \"$PORT\"\n".into());
        let plain = run_args(&music(), &place(), &BTreeMap::new());
        let args = run_args(&m, &place(), &BTreeMap::new());
        let image = args.iter().position(|a| *a == m.image).unwrap();
        assert_eq!(args[image + 1..], ["-c", m.start.as_deref().unwrap()]);
        let new: Vec<_> = args[..image]
            .iter()
            .filter(|a| !plain.contains(a))
            .collect();
        assert_eq!(new, ["--user=100:100", "--entrypoint=/bin/sh"]);
        assert_eq!(data_owner(&music(), &place()), 990);
        assert_eq!(data_owner(&m, &place()), 2_065_536 + 99);
        // One line in the unit, whatever the script holds.
        let unit = service(&m, &place(), &BTreeMap::new());
        assert!(
            unit.contains("\"cd /app\\nexec app \\\"$$PORT\\\"\\n\"\n"),
            "{unit}"
        );
    }

    #[test]
    fn env_can_name_this_sidecars_addresses() {
        let all = crate::catalog();
        let m = all.iter().find(|m| m.id == "vaultwarden").unwrap();
        let args = run_args(m, &place(), &BTreeMap::new());
        for must in [
            "--env=DOMAIN=https://vaultwarden.apps.10.12.194.1.sslip.io",
            "--env=ALLOWED_IFRAME_ANCESTORS=https://sidecar.10.12.194.1.sslip.io",
        ] {
            assert!(args.iter().any(|a| a == must), "missing {must}");
        }
        // Anything else in braces is the program's own business.
        let mut m = music();
        m.env.insert("X".into(), "{\"a\": {b}}".into());
        let args = run_args(&m, &place(), &BTreeMap::new());
        assert!(args.iter().any(|a| a == "--env=X={\"a\": {b}}"));
    }

    #[test]
    fn unknown_setting_values_fall_back() {
        let bad = BTreeMap::from([("scan".to_string(), "x\nExecStart=/bin/sh".to_string())]);
        let unit = service(&music(), &place(), &bad);
        assert!(!unit.contains("/bin/sh"));
        assert!(unit.contains("MemoryMax=384M"));
        assert!(unit.contains("User=sc-music"));
    }

    #[test]
    fn site_needs_sign_in_and_hides_the_cookie() {
        let site = caddy_site(&music(), &place());
        assert!(site.contains("\nmusic.apps.10.12.194.1.sslip.io {"));
        assert!(site.find("forward_auth").unwrap() < site.find("reverse_proxy").unwrap());
        assert!(site.contains("header_up Cookie \"authelia_session=[^;]*\" \"sidecar=1\""));
        assert_eq!(site.matches('{').count(), site.matches('}').count());
        assert!(site.contains("\tnot header Origin https://music.apps.10.12.194.1.sslip.io\n"));
        // No network: not through the browser either.
        assert!(site.contains("\"default-src 'self'"));
        let mut online = music();
        online.needs.network = Network::Internet;
        assert!(!caddy_site(&online, &place()).contains("default-src"));
    }

    #[test]
    fn names_cannot_break_out() {
        let mut m = music();
        m.name = "A\" } evil { %h \\".into();
        let unit = service(&m, &place(), &BTreeMap::new());
        assert!(unit.contains("Description=Sidecar add-on: A\" } evil { %%h \n"));
        let site = caddy_site(&m, &place());
        assert!(
            site.contains("respond \"A  evil  %h  isn't running."),
            "{site}"
        );
    }

    #[test]
    fn firewall_by_account() {
        let rule = |id: &str, uid, network| Rule {
            id: id.into(),
            uid,
            first_subuid: Some(2_065_536),
            network,
        };
        let text = firewall(&[
            rule("music", 990, Network::None),
            rule("ai-chat", 991, Network::Internet),
        ]);
        assert!(text.contains("meta skuid { 990, 2065536-2131071 } jump addon_music"));
        let music = &text[text.find("chain addon_music").unwrap()..];
        let music = &music[..music.find('}').unwrap()];
        assert_eq!(music.matches("accept").count(), 1, "only answers: {music}");
        assert!(text.contains("jump addon_ai_chat"));
        assert!(text.contains("192.168.0.0/16"));
    }
}
