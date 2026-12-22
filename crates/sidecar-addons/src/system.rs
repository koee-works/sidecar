//! The programs the manager runs. Every call names a fixed program and passes arguments one by
//! one (no shell), built from a checked manifest, never from the client's text.

use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{bail, Context, Result};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

pub async fn run(program: &str, args: &[&str]) -> Result<String> {
    run_for(program, args, None, Duration::from_secs(120)).await
}

pub async fn run_for(
    program: &str,
    args: &[&str],
    stdin: Option<&str>,
    limit: Duration,
) -> Result<String> {
    let mut child = Command::new(program)
        .args(args)
        .env("LC_ALL", "C.UTF-8")
        .stdin(if stdin.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .with_context(|| format!("starting {program}"))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        pipe.write_all(text.as_bytes()).await?;
    }
    let out = tokio::time::timeout(limit, child.wait_with_output())
        .await
        .with_context(|| format!("{program} took too long"))??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        let err = err.trim().lines().last().unwrap_or("").trim();
        bail!("{program} failed: {err}");
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Numeric id of a Linux account, if it exists.
pub fn uid_of(user: &str) -> Option<u32> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|l| {
        let mut f = l.split(':');
        (f.next() == Some(user))
            .then(|| f.nth(1)?.parse().ok())
            .flatten()
    })
}

pub async fn chown(path: &Path, owner: &str) -> Result<()> {
    let path = path.to_str().context("odd path")?;
    run("/usr/bin/chown", &[owner, path]).await.map(drop)
}

/// The kernel only offers the memory controller when the boot command line asks for it on a Pi.
pub fn memory_limits() -> bool {
    std::fs::read_to_string("/sys/fs/cgroup/cgroup.controllers")
        .is_ok_and(|s| s.split_whitespace().any(|c| c == "memory"))
}

/// This computer's processor, as container images name it.
pub fn container_arch() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "amd64",
        other => other,
    }
}

/// Free space where `dir` lives, in bytes.
pub fn free_bytes(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let c = std::ffi::CString::new(dir.as_os_str().as_bytes()).ok()?;
    let mut s = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    // SAFETY: valid C string and out pointer; `s` is read only after success.
    let s = unsafe {
        if libc::statvfs(c.as_ptr(), s.as_mut_ptr()) != 0 {
            return None;
        }
        s.assume_init()
    };
    #[allow(clippy::unnecessary_cast)] // u32 on some targets
    Some(s.f_bavail as u64 * s.f_frsize as u64)
}

/// An add-on's page answers on this localhost port. Asks for real: Podman accepts connections
/// from the moment the container starts, before the program inside listens.
pub async fn answers(port: u16) -> bool {
    use tokio::io::AsyncReadExt;
    let ask = async {
        let mut s = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        s.write_all(b"HEAD / HTTP/1.0\r\nHost: localhost\r\n\r\n")
            .await?;
        let mut start = [0u8; 5];
        s.read_exact(&mut start).await?;
        std::io::Result::Ok(&start == b"HTTP/")
    };
    matches!(
        tokio::time::timeout(Duration::from_secs(3), ask).await,
        Ok(Ok(true))
    )
}
