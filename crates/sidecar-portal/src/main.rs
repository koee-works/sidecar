//! `sidecar-portal`: see the library docs. Started by `sidecar-portal.path` when the helper
//! opens a captive portal sign-in, and exits when it ends.

use std::net::SocketAddr;

use anyhow::{bail, Context, Result};
use sidecar_net::portal::{PROXY_PORT, SESSION_FILE};
use sidecar_portal::{run, Config};

fn parse_args() -> Result<Config> {
    let mut cfg = Config {
        session_path: SESSION_FILE.into(),
        listen: SocketAddr::from(([0, 0, 0, 0], PROXY_PORT)),
        dev: false,
        probe_url: None,
    };
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        match a.as_str() {
            "--session" => cfg.session_path = args.next().context("--session needs a path")?.into(),
            "--listen" => {
                cfg.listen = args
                    .next()
                    .and_then(|s| s.parse().ok())
                    .context("--listen needs an address such as 127.0.0.1:8098")?
            }
            "--dev" => cfg.dev = true,
            "--probe-url" => cfg.probe_url = Some(args.next().context("--probe-url needs a URL")?),
            "-h" | "--help" => {
                println!(
                    "usage: sidecar-portal [--session PATH] [--listen ADDR:PORT] [--dev] [--probe-url URL]\n\n\
                     --dev        development: allow loopback destinations, don't bind to the\n\
                     \x20            portal network's interface\n\
                     --probe-url  the URL the start page asks (default: NetworkManager's check)"
                );
                std::process::exit(0);
            }
            other => bail!("unknown argument: {other}"),
        }
    }
    Ok(cfg)
}

#[tokio::main]
async fn main() -> Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "sidecar_portal=info".into()),
        )
        .init();
    run(parse_args()?).await
}
