//! First-boot setup: create the first sign-in user for Authelia, then start Authelia.
//!
//! A freshly flashed Sidecar has no users. Authelia's unit only starts once the users file
//! exists (`ConditionPathExists`), so this action creates that file exactly once. Creating it
//! with `create_new` makes the "only if nobody did it first" check atomic.

use std::io::Write;
use std::os::unix::fs::{chown, OpenOptionsExt};
use std::path::Path;

use anyhow::{bail, Context, Result};
use zbus::{proxy, zvariant::OwnedObjectPath, Connection};

#[proxy(
    interface = "org.freedesktop.systemd1.Manager",
    default_service = "org.freedesktop.systemd1",
    default_path = "/org/freedesktop/systemd1"
)]
trait SystemdManager {
    fn restart_unit(&self, name: &str, mode: &str) -> zbus::Result<OwnedObjectPath>;
}

pub fn users_exist(users_file: &Path) -> bool {
    users_file.exists()
}

pub fn users_yaml(username: &str, password_hash: &str) -> String {
    // Both values were validated (sidecar_proto::Request::validate): no quotes, no newlines.
    format!(
        "# Sidecar sign-in users, created by first-boot setup.\n\
         users:\n  {username}:\n    displayname: '{username}'\n    password: '{password_hash}'\n    \
         email: '{username}@sidecar.invalid'\n    groups: ['admins']\n"
    )
}

/// Looks up a user's uid and gid in /etc/passwd.
fn lookup_user(name: &str) -> Option<(u32, u32)> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|l| {
        let f: Vec<&str> = l.split(':').collect();
        (f.len() > 3 && f[0] == name).then(|| Some((f[2].parse().ok()?, f[3].parse().ok()?)))?
    })
}

pub async fn create_initial_user(
    users_file: &Path,
    unit: &str,
    username: &str,
    password_hash: &str,
) -> Result<()> {
    let mut f = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o640)
        .open(users_file)
    {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            bail!("setup is already done: a sign-in user exists")
        }
        Err(e) => {
            return Err(e).with_context(|| format!("creating {}", users_file.display()));
        }
    };
    f.write_all(users_yaml(username, password_hash).as_bytes())?;
    f.sync_all()?;
    drop(f);
    if let Some((uid, gid)) = lookup_user("authelia") {
        chown(users_file, Some(uid), Some(gid))
            .with_context(|| format!("handing {} to authelia", users_file.display()))?;
    }

    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    SystemdManagerProxy::new(&conn)
        .await?
        .restart_unit(unit, "replace")
        .await
        .with_context(|| format!("starting {unit}"))?;
    Ok(())
}

/// Restart Authelia. Its sessions are kept in memory, so this signs every browser out.
pub async fn end_sign_in_sessions(unit: &str) -> Result<()> {
    let conn = Connection::system()
        .await
        .context("could not reach the system D-Bus")?;
    SystemdManagerProxy::new(&conn)
        .await?
        .restart_unit(unit, "replace")
        .await
        .with_context(|| format!("restarting {unit}"))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn yaml_shape() {
        let y = users_yaml("karl", "$argon2id$v=19$m=65536,t=3,p=2$abc$def");
        assert!(y.contains("users:\n  karl:\n"));
        assert!(y.contains("password: '$argon2id$v=19$m=65536,t=3,p=2$abc$def'"));
    }

    #[tokio::test]
    async fn refuses_when_users_exist() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("users.yml");
        std::fs::write(&path, "users: {}").unwrap();
        let err = create_initial_user(&path, "authelia.service", "karl", "$argon2id$v=19$x")
            .await
            .unwrap_err();
        assert!(err.to_string().contains("already done"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "users: {}");
    }
}
