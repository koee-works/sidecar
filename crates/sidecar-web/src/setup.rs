//! First-boot setup: create the sign-in user from the browser, so a freshly flashed Sidecar
//! needs no SSH. Only works while no user exists, and only from the computer on the USB link.

use std::net::Ipv4Addr;
use std::sync::Arc;

use argon2::{Algorithm, Argon2, Params, Version};
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::engine::general_purpose::STANDARD_NO_PAD as B64;
use base64::Engine;
use serde::Deserialize;
use serde_json::json;
use sidecar_proto::{InterfaceKind, Request as HelperRequest, Response as HelperResponse};

use zeroize::Zeroizing;

use crate::helper::{self, CallResult};
use crate::vault::{VaultMode, VaultState};
use crate::AppState;

pub const MIN_PASSWORD_CHARS: usize = 12;

/// Hashes a password the way Authelia's file backend expects (argon2id PHC string), with the
/// same Pi-friendly cost as deploy/authelia/configuration.yml.tmpl.
pub fn authelia_hash(password: &str) -> anyhow::Result<String> {
    let (m, t, p) = (65536, 3, 2);
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|e| anyhow::anyhow!("no randomness: {e}"))?;
    let params = Params::new(m, t, p, Some(32)).map_err(|e| anyhow::anyhow!("{e}"))?;
    let mut out = [0u8; 32];
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(password.as_bytes(), &salt, &mut out)
        .map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(format!(
        "$argon2id$v=19$m={m},t={t},p={p}${}${}",
        B64.encode(salt),
        B64.encode(out)
    ))
}

/// The browser's address as Caddy saw it. Caddy replaces any X-Forwarded-For the client
/// sent, and the app only listens on localhost, so this header can be trusted.
fn client_ip(headers: &HeaderMap) -> Option<Ipv4Addr> {
    headers
        .get("x-forwarded-for")?
        .to_str()
        .ok()?
        .split(',')
        .next()?
        .trim()
        .parse()
        .ok()
}

fn in_cidr(ip: Ipv4Addr, cidr: &str) -> bool {
    let Some((addr, len)) = cidr.split_once('/') else {
        return false;
    };
    let (Ok(addr), Ok(len)) = (addr.parse::<Ipv4Addr>(), len.parse::<u32>()) else {
        return false;
    };
    if len > 32 {
        return false;
    }
    let mask = if len == 0 { 0 } else { u32::MAX << (32 - len) };
    (u32::from(ip) & mask) == (u32::from(addr) & mask)
}

/// True when the request came from the computer on the USB link, not from someone else on
/// a Wi-Fi network the Pi has joined.
async fn from_usb_host(state: &AppState, headers: &HeaderMap) -> bool {
    if state.setup_any_address {
        return true;
    }
    let Some(ip) = client_ip(headers) else {
        return false;
    };
    match helper::call(&state.helper_socket, &HelperRequest::NetworkStatus).await {
        CallResult::Ok(HelperResponse::NetworkStatus(n)) => n
            .interfaces
            .iter()
            .filter(|i| i.kind == InterfaceKind::UsbHost)
            .flat_map(|i| i.ipv4.iter())
            .any(|cidr| in_cidr(ip, cidr)),
        _ => false,
    }
}

async fn users_exist(state: &AppState) -> Result<bool, Response> {
    match helper::call(&state.helper_socket, &HelperRequest::SetupStatus).await {
        CallResult::Ok(HelperResponse::SetupStatus { users_exist }) => Ok(users_exist),
        other => Err(other.into_response()),
    }
}

fn error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub async fn status(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    match users_exist(&state).await {
        Err(r) => r,
        Ok(exists) => Json(json!({
            "needed": !exists,
            "allowed_here": from_usb_host(&state, &headers).await,
            // After a reset the account is gone but the vault (and its data) stays.
            "vault_exists": state.vault.state() != VaultState::Uninitialized,
            "wifi_countries": sidecar_proto::WIFI_COUNTRIES,
        }))
        .into_response(),
    }
}

#[derive(Deserialize)]
pub struct SetupIn {
    username: String,
    password: String,
    /// How the vault is protected: "account" (default) creates it now from the account
    /// password; "separate" leaves it for the dashboard, where a separate passphrase is chosen.
    #[serde(default)]
    vault: Option<VaultMode>,
    /// Turns Wi-Fi on. Left out: chosen later on the Network page.
    #[serde(default)]
    wifi_country: Option<String>,
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<SetupIn>,
) -> Response {
    match users_exist(&state).await {
        Err(r) => return r,
        Ok(true) => {
            return error(
                StatusCode::CONFLICT,
                "Setup is already done. Sign in instead.",
            )
        }
        Ok(false) => {}
    }
    if !from_usb_host(&state, &headers).await {
        return error(
            StatusCode::FORBIDDEN,
            "Setup only works from the computer plugged into the Sidecar's USB port.",
        );
    }
    let username = body.username.trim().to_lowercase();
    if !sidecar_proto::is_valid_username(&username) {
        return error(
            StatusCode::BAD_REQUEST,
            "Pick a user name of lowercase letters and digits, starting with a letter.",
        );
    }
    if body.password.chars().count() < MIN_PASSWORD_CHARS {
        return error(
            StatusCode::BAD_REQUEST,
            "Use at least 12 characters for the password.",
        );
    }
    if body.password.len() > 1024 {
        return error(StatusCode::BAD_REQUEST, "That password is too long.");
    }
    let country = body
        .wifi_country
        .map(|country| HelperRequest::WifiCountrySet { country });
    if let Some(Err(e)) = country.as_ref().map(HelperRequest::validate) {
        return error(StatusCode::BAD_REQUEST, &e);
    }
    let password = Zeroizing::new(body.password);
    let for_hash = password.clone();
    let hash = match tokio::task::spawn_blocking(move || authelia_hash(&for_hash)).await {
        Ok(Ok(h)) => h,
        _ => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Could not hash the password.",
            )
        }
    };
    let req = HelperRequest::SetInitialUser {
        username,
        password_hash: hash,
    };
    match helper::call(&state.helper_socket, &req).await {
        CallResult::Ok(HelperResponse::InitialUserCreated { username }) => {
            tracing::info!(%username, "first-boot setup created the sign-in user");
            let vault = create_vault(&state, body.vault, password).await;
            // Never fails the request: the account exists, and the Network page asks again.
            if let Some(req) = country {
                if let CallResult::ActionFailed(e) | CallResult::Unavailable(e) =
                    helper::call(&state.helper_socket, &req).await
                {
                    tracing::warn!("setup could not turn Wi-Fi on: {e}");
                }
            }
            let mut out = json!({ "username": username });
            out.as_object_mut().unwrap().extend(vault);
            Json(out).into_response()
        }
        other => other.into_response(),
    }
}

#[derive(Deserialize)]
pub struct ClockIn {
    unix_ms: u64,
}

/// The host's browser sends its time from the landing page and the setup page, so a Sidecar
/// that booted without internet gets a correct clock (and HTTPS certificates with correct
/// dates) before the browser first opens it over HTTPS. The helper only moves the clock
/// forward, and only while it hasn't been set over the network.
pub async fn clock(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Json(body): Json<ClockIn>,
) -> Response {
    if !from_usb_host(&state, &headers).await {
        return error(
            StatusCode::FORBIDDEN,
            "Only the computer plugged into the Sidecar's USB port can set its clock.",
        );
    }
    let req = HelperRequest::SetClockFromHost {
        unix_ms: body.unix_ms,
    };
    if let Err(e) = req.validate() {
        return error(StatusCode::BAD_REQUEST, &e);
    }
    match helper::call(&state.helper_socket, &req).await {
        CallResult::Ok(HelperResponse::ClockFromHost { changed }) => {
            Json(json!({ "changed": changed })).into_response()
        }
        other => other.into_response(),
    }
}

/// The vault part of setup. Never fails the request: the account already exists by now, and
/// the dashboard can create the vault later.
async fn create_vault(
    state: &Arc<AppState>,
    mode: Option<VaultMode>,
    password: Zeroizing<String>,
) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    if state.vault.state() != VaultState::Uninitialized {
        out.insert("vault".into(), "exists".into());
        return out;
    }
    if mode == Some(VaultMode::Separate) {
        out.insert("vault".into(), "later".into());
        return out;
    }
    let st = state.clone();
    let made = tokio::task::spawn_blocking(move || {
        let key = st.vault.setup(&password, VaultMode::Account);
        // Setup proves nothing about who signs in later, so the vault starts locked.
        st.vault.lock();
        key
    })
    .await;
    match made {
        Ok(Ok(recovery_key)) => {
            tracing::info!("first-boot setup created the vault from the account password");
            out.insert("vault".into(), "created".into());
            out.insert("recovery_key".into(), recovery_key.into());
        }
        other => {
            tracing::error!(?other, "first-boot setup could not create the vault");
            out.insert("vault".into(), "failed".into());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_format() {
        let h = authelia_hash("correct horse battery").unwrap();
        assert!(h.starts_with("$argon2id$v=19$m=65536,t=3,p=2$"), "{h}");
        assert!(sidecar_proto::is_valid_password_hash(&h), "{h}");
        assert_eq!(h.split('$').count(), 6);
    }

    #[test]
    fn cidr() {
        let ip = |s: &str| s.parse::<Ipv4Addr>().unwrap();
        assert!(in_cidr(ip("10.12.194.5"), "10.12.194.1/28"));
        assert!(!in_cidr(ip("10.12.194.20"), "10.12.194.1/28"));
        assert!(in_cidr(ip("192.168.137.1"), "192.168.137.42/24"));
        assert!(!in_cidr(ip("192.168.1.5"), "192.168.137.42/24"));
        assert!(!in_cidr(ip("1.2.3.4"), "garbage"));
    }

    #[test]
    fn forwarded_for() {
        let mut h = HeaderMap::new();
        h.insert("x-forwarded-for", "10.12.194.2, 127.0.0.1".parse().unwrap());
        assert_eq!(client_ip(&h), Some(ip4(10, 12, 194, 2)));
        assert_eq!(client_ip(&HeaderMap::new()), None);
    }

    fn ip4(a: u8, b: u8, c: u8, d: u8) -> Ipv4Addr {
        Ipv4Addr::new(a, b, c, d)
    }
}
