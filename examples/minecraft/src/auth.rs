//! Microsoft OAuth 2.0 device-code authentication, Xbox Live / XSTS / Minecraft Services
//! exchange, and credential persistence (OS keychain with local JSON fallback).

use crate::options::Options;
use reqwest::Client;
use reqwest::header::{ACCEPT, AUTHORIZATION, CONTENT_TYPE};
use serde::{Deserialize, Serialize};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use url::form_urlencoded;

const KEYRING_SERVICE: &str = "ristretto-minecraft";
const KEYRING_USER: &str = "msa-session";
const AUTH_FALLBACK_FILENAME: &str = "auth.json";

static TEMP_AUTH_COUNTER: AtomicU64 = AtomicU64::new(0);

const MSA_DEVICE_CODE_URL: &str =
    "https://login.microsoftonline.com/consumers/oauth2/v2.0/devicecode";
const MSA_TOKEN_URL: &str = "https://login.microsoftonline.com/consumers/oauth2/v2.0/token";
const XBL_AUTH_URL: &str = "https://user.auth.xboxlive.com/user/authenticate";
const XSTS_AUTH_URL: &str = "https://xsts.auth.xboxlive.com/xsts/authorize";
const MC_LOGIN_XBOX_URL: &str = "https://api.minecraftservices.com/authentication/login_with_xbox";
const MC_PROFILE_URL: &str = "https://api.minecraftservices.com/minecraft/profile";

/// Refresh cached Minecraft access tokens when fewer than 5 minutes remain.
const EXPIRY_SAFETY_MARGIN_SECS: u64 = 300;

/// Active player session passed to Minecraft's launch arguments.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct AuthSession {
    pub(crate) username: String,
    pub(crate) uuid: String,
    pub(crate) access_token: String,
    pub(crate) client_id: String,
    pub(crate) xuid: String,
    pub(crate) is_demo: bool,
}

impl fmt::Debug for AuthSession {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthSession")
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("access_token", &"<redacted>")
            .field("client_id", &self.client_id)
            .field("xuid", &self.xuid)
            .field("is_demo", &self.is_demo)
            .finish()
    }
}

impl AuthSession {
    /// Returns the unauthenticated session used for official Minecraft `--demo` mode.
    pub(crate) fn demo() -> Self {
        Self {
            username: "Player".to_string(),
            uuid: "00000000-0000-0000-0000-000000000000".to_string(),
            access_token: "0".to_string(),
            client_id: "0".to_string(),
            xuid: "0".to_string(),
            is_demo: true,
        }
    }
}

/// Persisted Microsoft/Minecraft token bundle stored in the OS keychain or `auth.json`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StoredAuth {
    pub(crate) client_id: String,
    pub(crate) msa_refresh_token: String,
    pub(crate) mc_access_token: String,
    pub(crate) mc_expires_at_epoch_secs: u64,
    pub(crate) username: String,
    pub(crate) uuid: String,
    pub(crate) xuid: String,
}

impl fmt::Debug for StoredAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("StoredAuth")
            .field("client_id", &self.client_id)
            .field("msa_refresh_token", &"<redacted>")
            .field("mc_access_token", &"<redacted>")
            .field("mc_expires_at_epoch_secs", &self.mc_expires_at_epoch_secs)
            .field("username", &self.username)
            .field("uuid", &self.uuid)
            .field("xuid", &self.xuid)
            .finish()
    }
}

impl StoredAuth {
    fn is_fresh(&self, now_epoch_secs: u64) -> bool {
        self.mc_expires_at_epoch_secs > now_epoch_secs.saturating_add(EXPIRY_SAFETY_MARGIN_SECS)
    }

    fn into_session(self) -> AuthSession {
        AuthSession {
            username: self.username,
            uuid: self.uuid,
            access_token: self.mc_access_token,
            client_id: self.client_id,
            xuid: self.xuid,
            is_demo: false,
        }
    }
}

/// Resolves the active session for the current launch.
///
/// - `--demo`: always returns [`AuthSession::demo`].
/// - `--login`: reuses/refreshes a stored session if valid, or initiates interactive Microsoft
///   device-code login using `--msa-client-id` / `$RISTRETTO_MC_CLIENT_ID`.
/// - Default (neither flag): reuses a stored session if present (auto-refreshing if online),
///   otherwise falls back to official `--demo` mode.
pub(crate) async fn resolve_session(
    client: &Client,
    options: &Options,
) -> Result<AuthSession, String> {
    if options.demo {
        return Ok(AuthSession::demo());
    }

    let load_dir = options.game_dir.clone();
    let cached = run_blocking_keyring(move || load_stored_auth(&load_dir)).await?;
    let now = now_epoch_secs();

    if let Some(stored) = cached {
        let client_matches = options
            .msa_client_id
            .as_deref()
            .is_none_or(|cid| cid == stored.client_id);
        if client_matches && stored.is_fresh(now) {
            println!(
                "[auth] Using cached Microsoft session for {}",
                stored.username
            );
            return Ok(stored.into_session());
        }
        if client_matches && !options.offline && !stored.msa_refresh_token.is_empty() {
            println!(
                "[auth] Refreshing Microsoft session for {}...",
                stored.username
            );
            match refresh_session(client, &stored.client_id, &stored.msa_refresh_token).await {
                Ok(refreshed) => {
                    let save_dir = options.game_dir.clone();
                    let to_save = refreshed.clone();
                    run_blocking_keyring(move || save_stored_auth(&save_dir, &to_save)).await?;
                    println!("[auth] Refreshed session for {}", refreshed.username);
                    return Ok(refreshed.into_session());
                }
                Err(err) if !options.login => {
                    eprintln!(
                        "[auth] Warning: failed to refresh cached session ({err}); falling back to --demo mode"
                    );
                    return Ok(AuthSession::demo());
                }
                Err(err) => {
                    eprintln!(
                        "[auth] Refresh failed ({err}); starting fresh device-code sign-in..."
                    );
                }
            }
        } else if options.offline && !options.login {
            eprintln!(
                "[auth] Cached session expired while --offline is set; falling back to --demo mode"
            );
            return Ok(AuthSession::demo());
        }
    }

    if !options.login {
        return Ok(AuthSession::demo());
    }

    let client_id = options.msa_client_id.as_deref().ok_or_else(|| {
        "Microsoft login requires an Azure AD application client ID with Xbox Live / Minecraft permissions.\n\
         Pass --msa-client-id <CLIENT_ID> or set the RISTRETTO_MC_CLIENT_ID environment variable,\n\
         or run without --login to play official Minecraft --demo mode."
            .to_string()
    })?;

    let fresh = device_code_login(client, client_id).await?;
    let save_dir = options.game_dir.clone();
    let to_save = fresh.clone();
    run_blocking_keyring(move || save_stored_auth(&save_dir, &to_save)).await?;
    println!("[auth] Signed in as {} ({})", fresh.username, fresh.uuid);
    Ok(fresh.into_session())
}

/// Runs a synchronous OS keyring operation on a dedicated non-Tokio OS thread so Linux's
/// `zbus-secret-service-keyring-store` (`rt-tokio`) never panics from nested `block_on` calls.
async fn run_blocking_keyring<T, F>(task: F) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce() -> Result<T, String> + Send + 'static,
{
    let (tx, rx) = tokio::sync::oneshot::channel();
    std::thread::Builder::new()
        .name("mc-keyring".to_string())
        .spawn(move || {
            let _ = tx.send(task());
        })
        .map_err(|err| format!("failed to spawn keyring worker thread: {err}"))?;
    rx.await
        .map_err(|_| "keyring worker thread terminated unexpectedly".to_string())?
}

/// Deletes stored Microsoft/Minecraft credentials from both the OS keychain and fallback JSON file.
pub(crate) fn clear_stored_auth(game_dir: &Path) -> Result<(), String> {
    let mut removed_any = false;
    match open_keyring_entry() {
        Ok(entry) => match entry.delete_credential() {
            Ok(()) => removed_any = true,
            Err(keyring_core::Error::NoEntry) => {}
            Err(err) => {
                eprintln!("[auth] Warning: could not delete OS keychain entry: {err}");
            }
        },
        Err(err) => {
            eprintln!("[auth] Warning: OS keychain unavailable: {err}");
        }
    }

    let fallback_path = fallback_auth_path(game_dir);
    if fallback_path.exists() {
        fs::remove_file(&fallback_path)
            .map_err(|err| format!("failed to remove {}: {err}", fallback_path.display()))?;
        removed_any = true;
    }

    if removed_any {
        println!("[auth] Cleared cached Microsoft/Minecraft credentials.");
    } else {
        println!("[auth] No cached Microsoft/Minecraft credentials found.");
    }
    Ok(())
}

fn open_keyring_entry() -> keyring_core::Result<keyring_core::Entry> {
    #[cfg(target_os = "macos")]
    let store: std::sync::Arc<keyring_core::CredentialStore> =
        apple_native_keyring_store::keychain::Store::new()?;
    #[cfg(target_os = "windows")]
    let store: std::sync::Arc<keyring_core::CredentialStore> =
        windows_native_keyring_store::Store::new()?;
    #[cfg(target_os = "linux")]
    let store: std::sync::Arc<keyring_core::CredentialStore> =
        zbus_secret_service_keyring_store::Store::new()?;
    #[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
    return Err(keyring_core::Error::NoDefaultStore);

    #[cfg(any(target_os = "macos", target_os = "windows", target_os = "linux"))]
    keyring_core::Entry::new_in_store(&store, KEYRING_SERVICE, KEYRING_USER)
}

fn fallback_auth_path(game_dir: &Path) -> PathBuf {
    game_dir.join(AUTH_FALLBACK_FILENAME)
}

fn load_stored_auth(game_dir: &Path) -> Result<Option<StoredAuth>, String> {
    match open_keyring_entry() {
        Ok(entry) => match read_keyring_auth(&entry) {
            Ok(Some(parsed)) => return Ok(Some(parsed)),
            Ok(None) => {}
            Err(err) => {
                eprintln!(
                    "[auth] Warning: OS keychain lookup failed ({err}); checking fallback auth file"
                );
            }
        },
        Err(err) => {
            eprintln!(
                "[auth] Warning: OS keychain unavailable ({err}); checking fallback auth file"
            );
        }
    }

    load_fallback_auth_file(&fallback_auth_path(game_dir))
}

fn read_keyring_auth(entry: &keyring_core::Entry) -> Result<Option<StoredAuth>, String> {
    match entry.get_secret() {
        Ok(bytes) => {
            if let Ok(parsed) = serde_json::from_slice::<StoredAuth>(&bytes) {
                return Ok(Some(parsed));
            }
            // Legacy entries written via `set_password` (e.g. UTF-16LE on Windows) are read via
            // `get_password` as a backwards-compatible fallback.
            if let Ok(raw) = entry.get_password() {
                let parsed: StoredAuth = serde_json::from_str(&raw)
                    .map_err(|err| format!("invalid auth JSON in OS keychain: {err}"))?;
                return Ok(Some(parsed));
            }
            Err("invalid auth JSON in OS keychain".to_string())
        }
        Err(keyring_core::Error::NoEntry) => Ok(None),
        Err(secret_err) => match entry.get_password() {
            Ok(raw) => {
                let parsed: StoredAuth = serde_json::from_str(&raw)
                    .map_err(|err| format!("invalid auth JSON in OS keychain: {err}"))?;
                Ok(Some(parsed))
            }
            Err(keyring_core::Error::NoEntry) => Ok(None),
            Err(_) => Err(secret_err.to_string()),
        },
    }
}

fn save_stored_auth(game_dir: &Path, stored: &StoredAuth) -> Result<(), String> {
    // Use compact JSON and raw UTF-8 secret bytes so Windows Credential Manager (2560-byte
    // CRED_MAX_CREDENTIAL_BLOB_SIZE) fits full Microsoft/Minecraft token bundles instead of
    // halving capacity via UTF-16LE `set_password`.
    let encoded = serde_json::to_string(stored).map_err(|err| format!("serialize auth: {err}"))?;
    #[cfg(unix)]
    let fallback_desc = "0600 JSON file";
    #[cfg(not(unix))]
    let fallback_desc = "local JSON file";
    match open_keyring_entry() {
        Ok(entry) => match entry.set_secret(encoded.as_bytes()) {
            Ok(()) => {
                // Remove stale fallback file if keychain storage succeeded.
                let fallback = fallback_auth_path(game_dir);
                if fallback.exists() {
                    let _ = fs::remove_file(fallback);
                }
                return Ok(());
            }
            Err(err) => {
                eprintln!(
                    "[auth] Warning: OS keychain save failed ({err}); falling back to {fallback_desc}"
                );
            }
        },
        Err(err) => {
            eprintln!(
                "[auth] Warning: OS keychain unavailable ({err}); falling back to {fallback_desc}"
            );
        }
    }

    save_fallback_auth_file(&fallback_auth_path(game_dir), &encoded)
}

fn load_fallback_auth_file(path: &Path) -> Result<Option<StoredAuth>, String> {
    if !path.exists() {
        return Ok(None);
    }
    let raw = fs::read_to_string(path)
        .map_err(|err| format!("failed to read {}: {err}", path.display()))?;
    let parsed: StoredAuth = serde_json::from_str(&raw)
        .map_err(|err| format!("invalid auth JSON in {}: {err}", path.display()))?;
    Ok(Some(parsed))
}

fn save_fallback_auth_file(path: &Path, encoded: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|err| format!("failed to create {}: {err}", parent.display()))?;
    }
    let seq = TEMP_AUTH_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let tmp_path = path.with_extension(format!("json.tmp-{}-{seq}-{nanos}", std::process::id()));
    if let Err(err) = write_restricted_file(&tmp_path, encoded.as_bytes()) {
        let _ = fs::remove_file(&tmp_path);
        return Err(err);
    }
    if let Err(err) = fs::rename(&tmp_path, path) {
        let _ = fs::remove_file(&tmp_path);
        return Err(format!("failed to install {}: {err}", path.display()));
    }
    Ok(())
}

fn write_restricted_file(path: &Path, bytes: &[u8]) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|err| format!("failed to create {}: {err}", path.display()))?;
        file.write_all(bytes)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o600))
            .map_err(|err| format!("failed to chmod 0600 {}: {err}", path.display()))?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)
            .map_err(|err| format!("failed to create {}: {err}", path.display()))?;
        file.write_all(bytes)
            .map_err(|err| format!("failed to write {}: {err}", path.display()))?;
        Ok(())
    }
}

fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[derive(Debug, Deserialize)]
struct DeviceCodeResponse {
    device_code: String,
    user_code: String,
    verification_uri: String,
    expires_in: u64,
    #[serde(default = "default_poll_interval")]
    interval: u64,
    message: Option<String>,
}

const fn default_poll_interval() -> u64 {
    5
}

#[derive(Debug, Deserialize)]
struct MsaTokenSuccess {
    access_token: String,
    #[serde(default)]
    refresh_token: String,
}

#[derive(Debug, Deserialize)]
struct MsaTokenError {
    error: String,
    error_description: Option<String>,
}

async fn device_code_login(client: &Client, client_id: &str) -> Result<StoredAuth, String> {
    let form = encode_form(&[
        ("client_id", client_id),
        ("scope", "XboxLive.signin offline_access"),
    ]);
    let response = client
        .post(MSA_DEVICE_CODE_URL)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|err| format!("Microsoft device-code request failed: {err}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|err| format!("read device-code response: {err}"))?;
    if !status.is_success() {
        return Err(format!(
            "Microsoft device-code request returned HTTP {status}: {body}"
        ));
    }
    let dc: DeviceCodeResponse =
        serde_json::from_str(&body).map_err(|err| format!("parse device-code JSON: {err}"))?;

    if let Some(message) = &dc.message {
        println!("\n[auth] {message}\n");
    } else {
        println!(
            "\n[auth] Open {} and enter code: {}\n",
            dc.verification_uri, dc.user_code
        );
    }

    let deadline = now_epoch_secs().saturating_add(dc.expires_in);
    let mut interval_secs = dc.interval.max(1);

    let msa_token = loop {
        if now_epoch_secs() >= deadline {
            return Err("Microsoft device-code login timed out before completion".to_string());
        }
        tokio::time::sleep(Duration::from_secs(interval_secs)).await;

        let poll_form = encode_form(&[
            ("grant_type", "urn:ietf:params:oauth:grant-type:device_code"),
            ("client_id", client_id),
            ("device_code", &dc.device_code),
        ]);
        let poll_resp = client
            .post(MSA_TOKEN_URL)
            .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(poll_form)
            .send()
            .await
            .map_err(|err| format!("Microsoft token poll failed: {err}"))?;
        let poll_status = poll_resp.status();
        let poll_body = poll_resp
            .text()
            .await
            .map_err(|err| format!("read token poll response: {err}"))?;
        if poll_status.is_success() {
            let token: MsaTokenSuccess = serde_json::from_str(&poll_body)
                .map_err(|err| format!("parse Microsoft token response: {err}"))?;
            break token;
        }
        let err_payload: MsaTokenError = serde_json::from_str(&poll_body).map_err(|err| {
            format!("Microsoft token endpoint returned HTTP {poll_status}: {poll_body} ({err})")
        })?;
        match err_payload.error.as_str() {
            "authorization_pending" => {}
            "slow_down" => interval_secs = interval_secs.saturating_add(5),
            "expired_token" => {
                return Err("Microsoft device code expired; retry --login".to_string());
            }
            "authorization_declined" => {
                return Err("Microsoft sign-in was declined".to_string());
            }
            other => {
                let detail = err_payload.error_description.unwrap_or_default();
                return Err(format!("Microsoft login error ({other}): {detail}"));
            }
        }
    };

    exchange_msa_for_minecraft(
        client,
        client_id,
        &msa_token.access_token,
        &msa_token.refresh_token,
    )
    .await
}

async fn refresh_session(
    client: &Client,
    client_id: &str,
    refresh_token: &str,
) -> Result<StoredAuth, String> {
    let form = encode_form(&[
        ("grant_type", "refresh_token"),
        ("client_id", client_id),
        ("refresh_token", refresh_token),
        ("scope", "XboxLive.signin offline_access"),
    ]);
    let response = client
        .post(MSA_TOKEN_URL)
        .header(CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(form)
        .send()
        .await
        .map_err(|err| format!("Microsoft token refresh failed: {err}"))?;
    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|err| format!("read refresh response: {err}"))?;
    if !status.is_success() {
        return Err(format!(
            "Microsoft token refresh returned HTTP {status}: {body}"
        ));
    }
    let token: MsaTokenSuccess =
        serde_json::from_str(&body).map_err(|err| format!("parse refresh JSON: {err}"))?;
    let next_refresh = if token.refresh_token.is_empty() {
        refresh_token
    } else {
        token.refresh_token.as_str()
    };
    exchange_msa_for_minecraft(client, client_id, &token.access_token, next_refresh).await
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct XblAuthRequest<'a> {
    properties: XblProperties<'a>,
    relying_party: &'a str,
    token_type: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct XblProperties<'a> {
    auth_method: &'a str,
    site_name: &'a str,
    rps_ticket: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct XstsAuthRequest<'a> {
    properties: XstsProperties<'a>,
    relying_party: &'a str,
    token_type: &'a str,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct XstsProperties<'a> {
    sandbox_id: &'a str,
    user_tokens: [&'a str; 1],
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct XboxTokenResponse {
    token: String,
    display_claims: XboxDisplayClaims,
}

#[derive(Debug, Deserialize)]
struct XboxDisplayClaims {
    xui: Vec<XboxXuiClaim>,
}

#[derive(Debug, Deserialize)]
struct XboxXuiClaim {
    uhs: String,
    #[serde(default)]
    xid: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct XstsErrorResponse {
    #[serde(rename = "XErr")]
    x_err: Option<u64>,
    message: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct McXboxLoginRequest {
    identity_token: String,
}

#[derive(Debug, Deserialize)]
struct McXboxLoginResponse {
    access_token: String,
    expires_in: u64,
}

#[derive(Debug, Deserialize)]
struct McProfileResponse {
    id: String,
    name: String,
}

async fn exchange_msa_for_minecraft(
    client: &Client,
    client_id: &str,
    msa_access_token: &str,
    msa_refresh_token: &str,
) -> Result<StoredAuth, String> {
    let xbl = authenticate_xbl(client, msa_access_token).await?;
    let (xsts_token, uhs, xuid) = authorize_xsts(client, &xbl.token).await?;
    let mc_login = login_minecraft_with_xbox(client, &uhs, &xsts_token).await?;
    let profile = fetch_minecraft_profile(client, &mc_login.access_token).await?;

    Ok(StoredAuth {
        client_id: client_id.to_string(),
        msa_refresh_token: msa_refresh_token.to_string(),
        mc_access_token: mc_login.access_token,
        mc_expires_at_epoch_secs: now_epoch_secs().saturating_add(mc_login.expires_in),
        username: profile.name,
        uuid: profile.id,
        xuid,
    })
}

async fn authenticate_xbl(
    client: &Client,
    msa_access_token: &str,
) -> Result<XboxTokenResponse, String> {
    let payload = XblAuthRequest {
        properties: XblProperties {
            auth_method: "RPS",
            site_name: "user.auth.xboxlive.com",
            rps_ticket: format!("d={msa_access_token}"),
        },
        relying_party: "http://auth.xboxlive.com",
        token_type: "JWT",
    };
    let body = serde_json::to_vec(&payload).map_err(|err| format!("xbl json: {err}"))?;
    let resp = client
        .post(XBL_AUTH_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|err| format!("Xbox Live auth failed: {err}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("read Xbox Live response: {err}"))?;
    if !status.is_success() {
        return Err(format!("Xbox Live auth returned HTTP {status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|err| format!("parse Xbox Live JSON: {err}"))
}

async fn authorize_xsts(
    client: &Client,
    xbl_token: &str,
) -> Result<(String, String, String), String> {
    let payload = XstsAuthRequest {
        properties: XstsProperties {
            sandbox_id: "RETAIL",
            user_tokens: [xbl_token],
        },
        relying_party: "rp://api.minecraftservices.com/",
        token_type: "JWT",
    };
    let body = serde_json::to_vec(&payload).map_err(|err| format!("xsts json: {err}"))?;
    let resp = client
        .post(XSTS_AUTH_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|err| format!("XSTS auth failed: {err}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("read XSTS response: {err}"))?;
    if !status.is_success() {
        return Err(format_xsts_error(status.as_u16(), &text));
    }
    let xsts: XboxTokenResponse =
        serde_json::from_str(&text).map_err(|err| format!("parse XSTS JSON: {err}"))?;
    let claim = xsts
        .display_claims
        .xui
        .first()
        .ok_or_else(|| "XSTS response missing xui user hash".to_string())?;
    let uhs = claim.uhs.clone();
    let xuid = claim.xid.clone().unwrap_or_else(|| "0".to_string());
    Ok((xsts.token, uhs, xuid))
}

async fn login_minecraft_with_xbox(
    client: &Client,
    uhs: &str,
    xsts_token: &str,
) -> Result<McXboxLoginResponse, String> {
    let payload = McXboxLoginRequest {
        identity_token: format!("XBL3.0 x={uhs};{xsts_token}"),
    };
    let body = serde_json::to_vec(&payload).map_err(|err| format!("mc login json: {err}"))?;
    let resp = client
        .post(MC_LOGIN_XBOX_URL)
        .header(CONTENT_TYPE, "application/json")
        .header(ACCEPT, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|err| format!("Minecraft Xbox login failed: {err}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("read Minecraft login response: {err}"))?;
    if !status.is_success() {
        return Err(format!("Minecraft login returned HTTP {status}: {text}"));
    }
    serde_json::from_str(&text).map_err(|err| format!("parse Minecraft login JSON: {err}"))
}

async fn fetch_minecraft_profile(
    client: &Client,
    mc_access_token: &str,
) -> Result<McProfileResponse, String> {
    let resp = client
        .get(MC_PROFILE_URL)
        .header(AUTHORIZATION, format!("Bearer {mc_access_token}"))
        .send()
        .await
        .map_err(|err| format!("Minecraft profile request failed: {err}"))?;
    let status = resp.status();
    let text = resp
        .text()
        .await
        .map_err(|err| format!("read Minecraft profile response: {err}"))?;
    if status.as_u16() == 404 {
        return Err(
            "This Microsoft account does not own Minecraft: Java Edition (run without --login for --demo mode)"
                .to_string(),
        );
    }
    if !status.is_success() {
        return Err(format!(
            "Minecraft profile lookup returned HTTP {status}: {text}"
        ));
    }
    serde_json::from_str(&text).map_err(|err| format!("parse Minecraft profile JSON: {err}"))
}

fn format_xsts_error(status: u16, body: &str) -> String {
    if let Ok(parsed) = serde_json::from_str::<XstsErrorResponse>(body)
        && let Some(code) = parsed.x_err
    {
        let hint = match code {
            2_148_916_233 => "this Microsoft account does not have an Xbox Live profile",
            2_148_916_235 => "Xbox Live is unavailable in this region",
            2_148_916_236 | 2_148_916_237 => "account requires adult verification on Xbox Live",
            2_148_916_238 => "child account must be added to a Microsoft Family before signing in",
            _ => parsed
                .message
                .as_deref()
                .unwrap_or("XSTS authorization rejected"),
        };
        return format!("XSTS authorization failed (XErr {code}): {hint}");
    }
    format!("XSTS authorization returned HTTP {status}: {body}")
}

fn encode_form(pairs: &[(&str, &str)]) -> String {
    let mut serializer = form_urlencoded::Serializer::new(String::new());
    for (key, value) in pairs {
        serializer.append_pair(key, value);
    }
    serializer.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fallback_auth_round_trips_with_restricted_permissions() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|err| err.to_string())?;
        let path = fallback_auth_path(dir.path());
        let stored = StoredAuth {
            client_id: "test-client".to_string(),
            msa_refresh_token: "refresh-tok".to_string(),
            mc_access_token: "mc-tok".to_string(),
            mc_expires_at_epoch_secs: 4_000_000_000,
            username: "Steve".to_string(),
            uuid: "1234567890abcdef1234567890abcdef".to_string(),
            xuid: "99999".to_string(),
        };
        let encoded = serde_json::to_string_pretty(&stored).map_err(|err| err.to_string())?;
        save_fallback_auth_file(&path, &encoded)?;

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&path)
                .map_err(|err| err.to_string())?
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load_fallback_auth_file(&path)?;
        assert_eq!(loaded, Some(stored));
        Ok(())
    }

    #[test]
    fn xsts_known_error_codes_produce_actionable_messages() {
        let body = r#"{"XErr":2148916233,"Message":""}"#;
        let msg = format_xsts_error(401, body);
        assert!(msg.contains("Xbox Live profile"));
    }

    #[test]
    fn stored_auth_freshness_respects_safety_margin() {
        let stored = StoredAuth {
            client_id: "c".to_string(),
            msa_refresh_token: "r".to_string(),
            mc_access_token: "a".to_string(),
            mc_expires_at_epoch_secs: 1000,
            username: "u".to_string(),
            uuid: "id".to_string(),
            xuid: "0".to_string(),
        };
        assert!(stored.is_fresh(600));
        assert!(!stored.is_fresh(700));
        assert!(!stored.is_fresh(1200));
    }

    #[test]
    fn debug_formatting_redacts_secret_tokens() {
        let stored = StoredAuth {
            client_id: "client-id".to_string(),
            msa_refresh_token: "super-secret-refresh-token".to_string(),
            mc_access_token: "super-secret-mc-token".to_string(),
            mc_expires_at_epoch_secs: 1234,
            username: "Steve".to_string(),
            uuid: "uuid-1".to_string(),
            xuid: "xuid-1".to_string(),
        };
        let stored_dbg = format!("{stored:?}");
        assert!(!stored_dbg.contains("super-secret-refresh-token"));
        assert!(!stored_dbg.contains("super-secret-mc-token"));
        assert!(stored_dbg.contains("<redacted>"));
        assert!(stored_dbg.contains("Steve"));

        let session = stored.into_session();
        let session_dbg = format!("{session:?}");
        assert!(!session_dbg.contains("super-secret-mc-token"));
        assert!(session_dbg.contains("<redacted>"));
        assert!(session_dbg.contains("Steve"));
    }
}
