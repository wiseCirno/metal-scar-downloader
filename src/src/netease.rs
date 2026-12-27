use crate::node_api::NodeResponse;
use anyhow::{Context, Result, anyhow, bail, ensure};
#[cfg(windows)]
use dpapi::secure_directory;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Duration;
#[cfg(not(test))]
use std::time::Instant;
use tauri::AppHandle;
// Advance the test clock instead of backdating challenges past VM boot.
#[cfg(test)]
use tokio::time::Instant;

mod auth;
mod qr_login;
use auth::Verification;
pub use auth::{
    AuthResult, AuthStage, MobileCode, VerificationStatus, close_verification, mobile_verification,
    open_verification, verification_qr, verification_status, verify_in_app,
};
pub use qr_login::{QrCodeInfo, QrStatus, cancel_qr, check_qr, start_qr};
#[cfg(windows)]
mod dpapi;
#[cfg(test)]
mod session_tests;

const MAX_SESSION_BYTES: u64 = 64 * 1024;
const PENDING_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone, Serialize, Default)]
pub struct AuthStatus {
    pub logged_in: bool,
    pub nickname: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct AudioSource {
    pub url: String,
    pub quality: String,
    pub format: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadApi {
    V1,
    Legacy,
}
impl DownloadApi {
    pub const ALL: [Self; 2] = [Self::V1, Self::Legacy];
    pub fn method(self) -> &'static str {
        match self {
            Self::V1 => "song_download_url_v1",
            Self::Legacy => "song_download_url",
        }
    }
    fn query(self, song_id: &str, level: &str, cookie: &str) -> Result<Value> {
        ensure!(
            matches!(level, "standard" | "exhigh" | "lossless" | "hires"),
            "NETEASE_QUALITY_UNSUPPORTED"
        );
        Ok(match self {
            Self::V1 => json!({"id":song_id,"level":level,"cookie":cookie,"randomCNIP":true}),
            Self::Legacy => {
                let bitrate = match level {
                    "standard" => 128000,
                    "exhigh" => 320000,
                    _ => 999000,
                };
                json!({"id":song_id,"br":bitrate,"cookie":cookie,"randomCNIP":true})
            }
        })
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct Session {
    cookie: String,
    #[serde(default)]
    nickname: String,
    #[serde(skip)]
    needs_migration: bool,
}

// A pending SMS challenge belongs to one number and never needs to survive a restart.
struct PendingLogin {
    phone: String,
    countrycode: String,
    created: Instant,
    cookie: String,
}

impl PendingLogin {
    fn matches(&self, phone: &str, countrycode: &str) -> bool {
        self.created.elapsed() < PENDING_TTL
            && self.phone == phone
            && self.countrycode == countrycode
    }
}

#[derive(Default)]
struct AuthState {
    sms: Option<PendingLogin>,
    qr: Option<qr_login::PendingQr>,
    verification: Option<Verification>,
}

impl AuthState {
    fn login_cookie(&self, phone: &str, countrycode: &str) -> AuthResult<String> {
        match self.sms.as_ref() {
            Some(p) if p.matches(phone, countrycode) => Ok(p.cookie.clone()),
            Some(p) if p.created.elapsed() >= PENDING_TTL => {
                Err(AuthStage::Input.error("NETEASE_CAPTCHA_EXPIRED"))
            }
            Some(_) => Err(AuthStage::Input.error("NETEASE_SMS_MISMATCH")),
            None => Ok(String::new()),
        }
    }
}

static SESSION_REQUEST: tokio::sync::Mutex<AuthState> = tokio::sync::Mutex::const_new(AuthState {
    sms: None,
    qr: None,
    verification: None,
});

fn storage_error(error: std::io::Error) -> anyhow::Error {
    match error.kind() {
        std::io::ErrorKind::PermissionDenied => anyhow!("NETEASE_PERMISSION"),
        _ => anyhow!("NETEASE_STORAGE"),
    }
}

pub(crate) fn storage_dir(app: &AppHandle) -> Result<PathBuf> {
    let app_data = crate::config::app_data_dir(app).map_err(|_| anyhow!("NETEASE_STORAGE"))?;
    fs::create_dir_all(&app_data).map_err(storage_error)?;
    let app_data_meta = fs::symlink_metadata(&app_data).map_err(storage_error)?;
    ensure!(
        !is_link_or_reparse(&app_data_meta) && app_data_meta.is_dir(),
        "NETEASE_STORAGE"
    );
    let canonical_base = app_data.canonicalize().map_err(storage_error)?;
    let dir = app_data.join("netease");
    match fs::create_dir(&dir) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(storage_error(error)),
    }
    let metadata = fs::symlink_metadata(&dir).map_err(storage_error)?;
    ensure!(
        !is_link_or_reparse(&metadata) && metadata.is_dir(),
        "NETEASE_STORAGE"
    );
    let canonical = dir.canonicalize().map_err(storage_error)?;
    ensure!(canonical.starts_with(&canonical_base), "NETEASE_STORAGE");
    Ok(canonical)
}

#[cfg(unix)]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

#[cfg(windows)]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    metadata.file_type().is_symlink() || metadata.file_attributes() & 0x400 != 0
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn is_link_or_reparse(metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_symlink()
}

fn read_private_session(path: &Path) -> Result<Option<Session>> {
    let metadata = match fs::symlink_metadata(path) {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(storage_error(error)),
    };
    ensure!(
        metadata.is_file() && !is_link_or_reparse(&metadata),
        "NETEASE_STORAGE"
    );
    ensure!(metadata.len() <= MAX_SESSION_BYTES, "NETEASE_STORAGE");
    let bytes = fs::read(path).map_err(storage_error)?;
    #[cfg(windows)]
    let (bytes, legacy) = {
        let value: Value =
            serde_json::from_slice(&bytes).map_err(|_| anyhow!("NETEASE_STORAGE"))?;
        if let Some(ciphertext) = value.get("dpapi").and_then(Value::as_str) {
            (
                dpapi::unprotect(
                    &hex::decode(ciphertext).map_err(|_| anyhow!("NETEASE_STORAGE"))?,
                )?,
                false,
            )
        } else {
            (bytes, true) // Legacy plain JSON. Migrate after successful verification.
        }
    };
    let mut session: Session =
        serde_json::from_slice(&bytes).map_err(|_| anyhow!("NETEASE_STORAGE"))?;
    let sanitized = merge_set_cookies(&session.cookie, std::iter::empty());
    session.needs_migration = sanitized != session.cookie;
    #[cfg(windows)]
    {
        session.needs_migration |= legacy;
    }
    session.cookie = sanitized;
    ensure!(has_login_cookie(&session.cookie), "NETEASE_SESSION");
    Ok(Some(session))
}

fn read_session(dir: &Path) -> Result<Option<Session>> {
    secure_directory(dir)?;
    read_private_session(&dir.join("session.json"))
}

fn write_private_session(path: &Path, session: &Session) -> Result<()> {
    let dir = path.parent().context("NETEASE_STORAGE")?;
    fs::create_dir_all(dir).map_err(storage_error)?;
    secure_directory(dir)?;
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            metadata.is_file() && !is_link_or_reparse(&metadata),
            "NETEASE_STORAGE"
        );
    }
    let mut nonce = [0_u8; 16];
    getrandom::getrandom(&mut nonce).map_err(|_| anyhow!("NETEASE_STORAGE"))?;
    let temp = dir.join(format!("session-{}.tmp", hex::encode(nonce)));
    let bytes = serde_json::to_vec(session).map_err(|_| anyhow!("NETEASE_STORAGE"))?;
    #[cfg(windows)]
    let bytes = serde_json::to_vec(&json!({"dpapi": hex::encode(dpapi::protect(&bytes)?)}))
        .map_err(|_| anyhow!("NETEASE_STORAGE"))?;
    ensure!(bytes.len() as u64 <= MAX_SESSION_BYTES, "NETEASE_STORAGE");
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let file = options.open(&temp).map_err(storage_error)?;
    let _cleanup = TempCleanup(temp.clone());
    let mut file = file;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        file.set_permissions(fs::Permissions::from_mode(0o600))
            .map_err(storage_error)?;
    }
    file.write_all(&bytes).map_err(storage_error)?;
    file.sync_all().map_err(storage_error)?;
    drop(file);
    fs::rename(&temp, path).map_err(storage_error)?;
    Ok(())
}

struct TempCleanup(PathBuf);

impl Drop for TempCleanup {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn remove_if_present(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(storage_error(error)),
    }
}

fn clear_local_credentials(dir: &Path) -> Result<()> {
    // Attempt every file even if one is unreadable or locked.
    let mut result = remove_if_present(&dir.join("session.json"));
    result = result.and(remove_if_present(&dir.join("pending.json")));
    for entry in fs::read_dir(dir).map_err(storage_error)? {
        let entry = entry.map_err(storage_error)?;
        let name = entry.file_name();
        if let Some(nonce) = name
            .to_str()
            .and_then(|n| n.strip_prefix("session-"))
            .and_then(|n| n.strip_suffix(".tmp"))
            && nonce.len() == 32
            && nonce.bytes().all(|b| b.is_ascii_hexdigit())
        {
            result = result.and(remove_if_present(&entry.path()));
        }
    }
    result
}

#[cfg(unix)]
fn secure_directory(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(path, fs::Permissions::from_mode(0o700))
        .map_err(|_| anyhow!("NETEASE_PERMISSION"))
}

#[cfg(not(any(unix, windows)))]
fn secure_directory(_path: &Path) -> Result<()> {
    bail!("NETEASE_PERMISSION")
}

fn valid_cookie_name(key: &str) -> bool {
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-.".contains(&b))
        && !matches!(
            key.to_ascii_lowercase().as_str(),
            "path"
                | "domain"
                | "expires"
                | "max-age"
                | "samesite"
                | "priority"
                | "secure"
                | "httponly"
                | "partitioned"
                | "__proto__"
                | "prototype"
                | "constructor"
        )
}

fn cookie_map(cookie: &str) -> BTreeMap<String, String> {
    cookie
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()))
        .filter(|(key, value)| {
            valid_cookie_name(key) && !value.is_empty() && !value.chars().any(char::is_control)
        })
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

fn has_login_cookie(cookie: &str) -> bool {
    cookie_map(cookie).contains_key("MUSIC_U")
}

fn anonymous_login_cookie(cookie: &str) -> String {
    cookie_map(cookie)
        .into_iter()
        .filter(|(key, _)| !matches!(key.as_str(), "MUSIC_U" | "MUSIC_A" | "__csrf"))
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn expired_cookie(attributes: std::str::Split<'_, char>) -> bool {
    let mut expired = false;
    for attr in attributes {
        let Some((key, value)) = attr.trim().split_once('=') else {
            continue;
        };
        if key.eq_ignore_ascii_case("max-age")
            && let Ok(age) = value.trim().parse::<i64>()
        {
            return age <= 0;
        }
        if key.eq_ignore_ascii_case("expires") {
            expired = chrono::DateTime::parse_from_rfc2822(&value.trim().replace('-', " "))
                .is_ok_and(|date| date <= chrono::Utc::now());
        }
    }
    expired
}

fn merge_set_cookies(cookie: &str, values: impl Iterator<Item = String>) -> String {
    let mut all = cookie_map(cookie);
    for header in values {
        let mut parts = header.split(';');
        let Some((key, value)) = parts.next().and_then(|pair| pair.trim().split_once('=')) else {
            continue;
        };
        let (key, value) = (key.trim(), value.trim());
        if !valid_cookie_name(key) || value.chars().any(char::is_control) {
            continue;
        }
        if value.is_empty() || expired_cookie(parts) {
            all.remove(key);
        } else {
            all.insert(key.to_string(), value.to_string());
        }
    }
    all.into_iter()
        .map(|(key, value)| format!("{key}={value}"))
        .collect::<Vec<_>>()
        .join("; ")
}

fn is_risk(code: i64, body: &Value) -> bool {
    if matches!(code, -462 | 429 | 503 | 509 | 405) {
        return true;
    }
    let text = [
        body.get("message"),
        body.get("msg"),
        body.pointer("/data/message"),
        body.pointer("/data/msg"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .unwrap_or_default();
    text.contains("风控")
        || text.contains("風控")
        || text.contains("高频")
        || text.contains("高頻")
        || text.to_ascii_lowercase().contains("risk")
}

fn api_code(body: &Value) -> Result<i64> {
    body.get("code")
        .and_then(|value| value.as_i64().or_else(|| value.as_str()?.parse().ok()))
        .ok_or_else(|| anyhow!("NETEASE_RESPONSE"))
}

fn parse_source_data<'a>(
    data: &'a Value,
    song_id: &str,
    requested: &str,
) -> Result<(&'a str, &'a str, &'a str)> {
    if data.get("code").is_some() {
        let code = api_code(data)?;
        match code {
            -103 => bail!("NETEASE_DOWNLOAD_UNAVAILABLE"),
            -105 => bail!("NETEASE_DOWNLOAD_NOT_PERMITTED"),
            _ => ensure!(code == 200, "NETEASE_SOURCE_REJECTED"),
        }
    }
    if let Some(id) = data.get("id") {
        let returned_id = id
            .as_u64()
            .map(|value| value.to_string())
            .or_else(|| id.as_str().map(str::to_string));
        ensure!(
            returned_id.as_deref() == Some(song_id),
            "NETEASE_SOURCE_INVALID"
        );
    } else {
        bail!("NETEASE_SOURCE_INVALID");
    }
    ensure!(
        data.get("freeTrialInfo").is_none_or(Value::is_null),
        "NETEASE_SOURCE_PREVIEW"
    );
    for flag in ["freeTrial", "preview", "isPreview", "isFreeTrial"] {
        if let Some(value) = data.get(flag) {
            ensure!(value.as_bool() == Some(false), "NETEASE_SOURCE_PREVIEW");
        }
    }
    let url = data
        .get("url")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("NETEASE_SOURCE_MISSING"))?;
    let actual_level = data
        .get("level")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("NETEASE_SOURCE_QUALITY_UNVERIFIED"))?;
    ensure!(actual_level == requested, "NETEASE_QUALITY_UNAVAILABLE");
    let format = data
        .get("type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            data.get("encodeType")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
        })
        .ok_or_else(|| anyhow!("NETEASE_SOURCE_MISSING"))?;
    Ok((url, actual_level, format))
}

fn normalize_source_url(value: &str) -> Result<reqwest::Url> {
    let mut parsed = reqwest::Url::parse(value).map_err(|_| anyhow!("NETEASE_SOURCE_INVALID"))?;
    ensure!(
        parsed.host_str().is_some()
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.fragment().is_none(),
        "NETEASE_SOURCE_INVALID"
    );
    if parsed.scheme() == "http" {
        let host = parsed.host_str().unwrap_or_default();
        let known_cdn = ["music.126.net", "music.163.com", "music.163.net"]
            .iter()
            .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")));
        ensure!(known_cdn, "NETEASE_SOURCE_INVALID");
        parsed
            .set_scheme("https")
            .map_err(|_| anyhow!("NETEASE_SOURCE_INVALID"))?;
    }
    ensure!(parsed.scheme() == "https", "NETEASE_SOURCE_INVALID");
    Ok(parsed)
}

fn nickname(body: &Value) -> String {
    [
        body.pointer("/profile/nickname"),
        body.pointer("/data/profile/nickname"),
    ]
    .into_iter()
    .flatten()
    .find_map(Value::as_str)
    .unwrap_or_default()
    .to_string()
}

fn call_query(cookie: &str, values: Value) -> Value {
    let mut values = values;
    if let Some(object) = values.as_object_mut() {
        object.insert("cookie".into(), json!(cookie));
    }
    values
}

fn update_session(dir: &Path, session: &Session, cookies: Vec<String>, name: &str) -> Result<bool> {
    let cookie = merge_set_cookies(&session.cookie, cookies.into_iter());
    let path = dir.join("session.json");
    if !has_login_cookie(&cookie) {
        remove_if_present(&path)?;
        return Ok(false);
    }
    if session.needs_migration || session.cookie != cookie || name != session.nickname {
        write_private_session(
            &path,
            &Session {
                cookie,
                nickname: name.to_string(),
                needs_migration: false,
            },
        )?;
    }
    Ok(true)
}

// Only confirmed authenticated responses may rotate credentials. Transient
// failures must never replace a good session with an anonymous or empty one.
fn check_response(
    dir: &Path,
    session: Option<&Session>,
    response: NodeResponse,
    rejected: &'static str,
) -> Result<Value> {
    let code = api_code(&response.body)?;
    ensure!(!is_risk(code, &response.body), "NETEASE_RISK_CONTROL");
    if matches!(code, 301 | 401) {
        if session.is_some() {
            remove_if_present(&dir.join("session.json"))?;
        }
        bail!("NETEASE_AUTH_REQUIRED");
    }
    ensure!(code == 200, rejected);
    if let Some(session) = session {
        ensure!(
            update_session(dir, session, response.cookies, &session.nickname)?,
            "NETEASE_AUTH_REQUIRED"
        );
    }
    Ok(response.body)
}

// Detect a read-only profile before requesting an SMS or using a one-time code.
fn prepare_login(dir: &Path) -> Result<()> {
    secure_directory(dir)?;
    remove_if_present(&dir.join("pending.json"))?;
    tempfile::NamedTempFile::new_in(dir)
        .map_err(storage_error)?
        .close()
        .map_err(storage_error)?;
    Ok(())
}

fn check_login_reply(
    stage: AuthStage,
    response: &NodeResponse,
    cookie: &str,
    state: &mut AuthState,
) -> AuthResult<()> {
    let mut body = &response.body;
    let mut code = stage.wrap(api_code(body))?;
    if code == 200 && body.pointer("/data/code").is_some() {
        body = &body["data"];
        code = stage.wrap(api_code(body))?;
    }
    if code == 200 {
        if body.get("data").and_then(Value::as_bool) == Some(false) {
            return Err(stage.rejected(code, body));
        }
        return Ok(());
    }
    let mut error = stage.rejected(code, body);
    if error.code == "NETEASE_VERIFICATION_REQUIRED" {
        // Retain rotated challenge cookies for this attempt only. A rejected
        // response can never create an authenticated session.
        let cookie = merge_set_cookies(
            cookie,
            response.cookies.iter().cloned().chain(["MUSIC_U=".into()]),
        );
        if stage == AuthStage::Login
            && let Some(sms) = &mut state.sms
        {
            sms.cookie.clone_from(&cookie);
        }
        state.verification = Verification::from_response(body, &cookie);
        error.verification_available = state
            .verification
            .as_ref()
            .is_some_and(Verification::has_qr);
        error.verification_page = state
            .verification
            .as_ref()
            .is_some_and(Verification::has_page);
    }
    Err(error)
}

pub async fn send_captcha(app: &AppHandle, phone: &str, countrycode: &str) -> AuthResult<()> {
    AuthStage::Input.wrap(validate_phone(phone, countrycode))?;
    let mut state = SESSION_REQUEST.lock().await;
    AuthStage::Preflight.wrap(storage_dir(app).and_then(|dir| prepare_login(&dir)))?;
    state.qr = None;
    state.verification = None;
    let stage = AuthStage::SendSms;
    let response = stage.wrap(
        crate::node_api::call(
            app,
            "captcha_sent",
            json!({"phone":phone,"ctcode":countrycode,"cookie":""}),
        )
        .await,
    )?;
    remember_sms(&mut state, phone, countrycode, response)
}

fn remember_sms(
    state: &mut AuthState,
    phone: &str,
    countrycode: &str,
    response: NodeResponse,
) -> AuthResult<()> {
    check_login_reply(AuthStage::SendSms, &response, "", state)?;
    // Only cookies from this fresh SMS exchange may accompany its code.
    // Never import a signed-in account from a captcha response.
    let cookie = merge_set_cookies("", response.cookies.into_iter().chain(["MUSIC_U=".into()]));
    state.sms = Some(PendingLogin {
        phone: phone.to_owned(),
        countrycode: countrycode.to_owned(),
        created: Instant::now(),
        cookie,
    });
    Ok(())
}

fn finish_login(
    dir: &Path,
    pending: &str,
    response: NodeResponse,
    state: &mut AuthState,
) -> AuthResult<AuthStatus> {
    check_login_reply(AuthStage::Login, &response, pending, state)?;
    save_login(dir, pending, response, state, 200)
}

fn save_login(
    dir: &Path,
    pending: &str,
    response: NodeResponse,
    state: &mut AuthState,
    success_code: i64,
) -> AuthResult<AuthStatus> {
    // The package joins Set-Cookie records (including their attributes) in
    // body.cookie. Apply the original records last so explicit deletions win.
    let base = anonymous_login_cookie(pending);
    let body_cookie = response
        .body
        .get("cookie")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let cookie = merge_set_cookies(&base, body_cookie.split(';').map(str::to_owned));
    let cookie = merge_set_cookies(&cookie, response.cookies.into_iter());
    if !has_login_cookie(&cookie) {
        let mut error = AuthStage::ReceiveSession.error("NETEASE_SESSION");
        error.upstream_code = Some(success_code);
        return Err(error);
    }
    let nickname = nickname(&response.body);
    AuthStage::SaveSession.wrap(remove_if_present(&dir.join("pending.json")))?;
    AuthStage::SaveSession.wrap(write_private_session(
        &dir.join("session.json"),
        &Session {
            cookie,
            nickname: nickname.clone(),
            needs_migration: false,
        },
    ))?;
    *state = AuthState::default();
    Ok(AuthStatus {
        logged_in: true,
        nickname,
    })
}

pub async fn login(
    app: &AppHandle,
    phone: &str,
    countrycode: &str,
    captcha: &str,
) -> AuthResult<AuthStatus> {
    AuthStage::Input.wrap(validate_phone(phone, countrycode))?;
    if captcha.is_empty() || captcha.len() > 32 || !captcha.bytes().all(|b| b.is_ascii_digit()) {
        return Err(AuthStage::Input.error("NETEASE_CAPTCHA_INVALID"));
    }
    let mut state = SESSION_REQUEST.lock().await;
    let cookie = state.login_cookie(phone, countrycode)?;
    let dir = AuthStage::Preflight.wrap(storage_dir(app))?;
    AuthStage::Preflight.wrap(prepare_login(&dir))?;
    state.qr = None;
    state.verification = None;
    let response = AuthStage::Login.wrap(
        crate::node_api::call(
            app,
            "login_cellphone",
            json!({
                "phone":phone, "countrycode":countrycode, "captcha":captcha, "sca":"",
                "cookie":cookie
            }),
        )
        .await,
    )?;
    finish_login(&dir, &cookie, response, &mut state)
}

fn verify_status(dir: &Path, session: &Session, response: NodeResponse) -> AuthResult<AuthStatus> {
    let stage = AuthStage::CheckSession;
    let outer = &response.body;
    let body = if outer.get("code").is_none() || stage.wrap(api_code(outer))? == 200 {
        outer
            .get("data")
            .filter(|data| data.is_object())
            .unwrap_or(outer)
    } else {
        outer
    };
    let code = if body.get("code").is_some() {
        stage.wrap(api_code(body))?
    } else {
        stage.wrap(api_code(outer))?
    };
    let account = body.get("account");
    let profile = body.get("profile");
    let anonymous = code == 200
        && (account.is_some() || profile.is_some())
        && account.is_none_or(Value::is_null)
        && profile.is_none_or(Value::is_null);
    if matches!(code, 301 | 401) || anonymous {
        AuthStage::ClearSession.wrap(remove_if_present(&dir.join("session.json")))?;
        return Ok(AuthStatus::default());
    }
    if code != 200 {
        return Err(stage.rejected(code, body));
    }
    if !account.is_some_and(Value::is_object) && !profile.is_some_and(Value::is_object) {
        return Err(stage.error("NETEASE_RESPONSE"));
    }
    let mut name = nickname(body);
    if name.is_empty() {
        name.clone_from(&session.nickname);
    }
    if !AuthStage::SaveSession.wrap(update_session(dir, session, response.cookies, &name))? {
        return Ok(AuthStatus::default());
    }
    Ok(AuthStatus {
        logged_in: true,
        nickname: name,
    })
}

pub async fn auth_status(app: &AppHandle) -> AuthResult<AuthStatus> {
    let _guard = SESSION_REQUEST.lock().await;
    let dir = AuthStage::LoadSession.wrap(storage_dir(app))?;
    // Pre-migration builds wrote the phone and challenge to disk.
    AuthStage::ClearSession.wrap(remove_if_present(&dir.join("pending.json")))?;
    let Some(session) = AuthStage::LoadSession.wrap(read_session(&dir))? else {
        return Ok(AuthStatus::default());
    };
    let response = AuthStage::CheckSession
        .wrap(crate::node_api::call(app, "login_status", json!({"cookie":session.cookie})).await)?;
    verify_status(&dir, &session, response)
}

async fn logout_from<F, Fut>(dir: &Path, remote: F) -> Result<bool>
where
    F: FnOnce(String) -> Fut,
    Fut: std::future::Future<Output = Result<NodeResponse>>,
{
    let session = read_session(dir);
    // Local sign-out must work even if the file cannot be decoded or the
    // network is down. The bool only reports remote acknowledgement.
    clear_local_credentials(dir)?;
    let session = match session {
        Ok(Some(session)) => session,
        Ok(None) => return Ok(true),
        Err(_) => return Ok(false),
    };
    let response = tokio::time::timeout(Duration::from_secs(8), remote(session.cookie)).await;
    Ok(matches!(response, Ok(Ok(reply)) if matches!(api_code(&reply.body), Ok(200 | 301 | 401))))
}

pub async fn logout(app: &AppHandle) -> AuthResult<bool> {
    let mut state = SESSION_REQUEST.lock().await;
    *state = AuthState::default();
    let stage = AuthStage::ClearSession;
    stage.wrap(
        logout_from(&stage.wrap(storage_dir(app))?, |cookie| async move {
            crate::node_api::call(app, "logout", json!({"cookie":cookie})).await
        })
        .await,
    )
}

fn check_catalog_response(method: &str, body: &Value) -> Result<()> {
    let code = api_code(body)?;
    if code == -462 {
        bail!(if method == "album" {
            "NETEASE_ALBUM_VERIFICATION"
        } else {
            "NETEASE_CATALOG_VERIFICATION"
        });
    }
    ensure!(!is_risk(code, body), "NETEASE_RISK_CONTROL");
    ensure!(code == 200, "NETEASE_CATALOG_REJECTED");
    Ok(())
}

// One read-only session for the entire refresh. The outer SESSION_LOCK
// serializes login/logout and downloads. Public metadata responses must
// never replace saved credentials or invalidate a working download session.
pub(crate) struct Catalog<'a> {
    app: &'a AppHandle,
    cookie: String,
}

pub(crate) struct ArtistPage {
    pub songs: Vec<Value>,
    pub more: Option<bool>,
}

fn catalog_cookie(dir: &Path) -> Result<String> {
    Ok(read_session(dir)?
        .map(|session| session.cookie)
        .unwrap_or_default())
}

impl<'a> Catalog<'a> {
    pub(crate) async fn open(app: &'a AppHandle) -> Result<Self> {
        let _guard = SESSION_REQUEST.lock().await;
        let cookie = catalog_cookie(&storage_dir(app)?)?;
        Ok(Self { app, cookie })
    }

    async fn request(&self, method: &'static str, query: Value) -> Result<Value> {
        let response =
            crate::node_api::call(self.app, method, call_query(&self.cookie, query)).await?;
        check_catalog_response(method, &response.body)?;
        Ok(response.body)
    }

    pub(crate) async fn artist_songs(
        &self,
        artist_id: &str,
        offset: u64,
        limit: u64,
    ) -> Result<ArtistPage> {
        ensure!(
            !artist_id.is_empty() && artist_id.bytes().all(|b| b.is_ascii_digit()),
            "NETEASE_REQUEST"
        );
        ensure!(limit > 0 && limit <= 100, "NETEASE_REQUEST");
        let mut body = self
            .request(
                "artist_songs",
                json!({"id":artist_id,"offset":offset,"limit":limit,"order":"hot"}),
            )
            .await?;
        let more = body
            .get("more")
            .or_else(|| body.pointer("/data/more"))
            .and_then(Value::as_bool);
        let items = if body.get("songs").is_some() {
            body["songs"].take()
        } else if body.pointer("/data/songs").is_some() {
            body["data"]["songs"].take()
        } else {
            body["data"].take()
        };
        let Value::Array(songs) = items else {
            bail!("NETEASE_RESPONSE")
        };
        Ok(ArtistPage { songs, more })
    }

    pub(crate) async fn album_date(&self, album_id: &str) -> Result<Option<String>> {
        ensure!(
            !album_id.is_empty() && album_id.bytes().all(|b| b.is_ascii_digit()),
            "NETEASE_REQUEST"
        );
        let body = self.request("album", json!({"id":album_id})).await?;
        Ok(crate::models::publish_date(&body["album"]["publishTime"]))
    }
}

pub async fn fetch_song_detail(
    app: &AppHandle,
    song: &crate::models::SongDetail,
) -> Result<crate::models::SongDetail> {
    ensure!(
        !song.id.is_empty() && song.id.bytes().all(|b| b.is_ascii_digit()),
        "NETEASE_REQUEST"
    );
    let _guard = SESSION_REQUEST.lock().await;
    let dir = storage_dir(app)?;
    let session = read_session(&dir)?;
    let cookie = session.as_ref().map(|s| s.cookie.as_str()).unwrap_or("");
    let response = crate::node_api::call(
        app,
        "song_detail",
        call_query(cookie, json!({"ids":song.id,"randomCNIP":true})),
    )
    .await?;
    let body = check_response(&dir, session.as_ref(), response, "NETEASE_RESPONSE")?;
    let detail = body
        .get("songs")
        .and_then(Value::as_array)
        .and_then(|songs| {
            songs.iter().find(|d| {
                d["id"].as_u64().is_some_and(|id| song.id == id.to_string())
                    || d["id"].as_str() == Some(song.id.as_str())
            })
        })
        .ok_or_else(|| anyhow!("NETEASE_RESPONSE"))?;
    let mut enriched = song.clone();
    enriched.merge_netease_detail(detail);
    Ok(enriched)
}

pub async fn fetch_song_source(
    app: &AppHandle,
    song_id: &str,
    level: &str,
    api: DownloadApi,
) -> Result<AudioSource> {
    ensure!(
        !song_id.is_empty() && song_id.bytes().all(|b| b.is_ascii_digit()),
        "NETEASE_REQUEST"
    );
    ensure!(
        matches!(level, "standard" | "exhigh" | "lossless" | "hires"),
        "NETEASE_QUALITY_UNSUPPORTED"
    );
    let _guard = SESSION_REQUEST.lock().await;
    let dir = storage_dir(app)?;
    let session = read_session(&dir)?.ok_or_else(|| anyhow!("NETEASE_AUTH_REQUIRED"))?;
    let response = crate::node_api::call(
        app,
        api.method(),
        api.query(song_id, level, &session.cookie)?,
    )
    .await?;
    let body = check_response(&dir, Some(&session), response, "NETEASE_SOURCE_REJECTED")?;
    let data = body
        .pointer("/data/0")
        .or_else(|| body.get("data"))
        .filter(|v| v.is_object())
        .ok_or_else(|| anyhow!("NETEASE_SOURCE_MISSING"))?;
    if matches!(api_code(data), Ok(301 | 401)) {
        remove_if_present(&dir.join("session.json"))?;
        bail!("NETEASE_AUTH_REQUIRED");
    }
    if let Ok(code) = api_code(data)
        && is_risk(code, data)
    {
        bail!("NETEASE_RISK_CONTROL");
    }
    let (url, quality, format) = parse_source_data(data, song_id, level)?;
    let parsed = normalize_source_url(url)?;
    Ok(AudioSource {
        url: parsed.to_string(),
        quality: quality.to_string(),
        format: format.to_ascii_lowercase(),
    })
}

pub async fn fetch_lyric(app: &AppHandle, id: &str) -> Result<Option<String>> {
    ensure!(
        !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()),
        "NETEASE_REQUEST"
    );
    let _guard = SESSION_REQUEST.lock().await;
    let dir = storage_dir(app)?;
    let session = read_session(&dir)?.ok_or_else(|| anyhow!("NETEASE_AUTH_REQUIRED"))?;
    let response = crate::node_api::call(
        app,
        "lyric",
        json!({"id":id,"cookie":session.cookie,"randomCNIP":true}),
    )
    .await?;
    let body = check_response(&dir, Some(&session), response, "NETEASE_LYRIC_REJECTED")?;
    Ok(body
        .pointer("/lrc/lyric")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string))
}

fn validate_phone(phone: &str, countrycode: &str) -> Result<()> {
    ensure!(
        (6..=18).contains(&phone.len()) && phone.bytes().all(|b| b.is_ascii_digit()),
        "NETEASE_PHONE_INVALID"
    );
    ensure!(
        (1..=4).contains(&countrycode.len()) && countrycode.bytes().all(|b| b.is_ascii_digit()),
        "NETEASE_PHONE_INVALID"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn download_api_queries_use_separate_endpoints_and_verified_levels() {
        assert_eq!(DownloadApi::V1.method(), "song_download_url_v1");
        assert_eq!(DownloadApi::Legacy.method(), "song_download_url");
        for (level, bitrate) in [
            ("hires", 999000),
            ("lossless", 999000),
            ("exhigh", 320000),
            ("standard", 128000),
        ] {
            let v1 = DownloadApi::V1.query("123", level, "").unwrap();
            let old = DownloadApi::Legacy.query("123", level, "").unwrap();
            assert_eq!(v1["level"], level);
            assert_eq!(old["br"], bitrate);
            assert!(old.get("level").is_none());
            assert_eq!(old["id"], "123");
        }
        assert!(DownloadApi::Legacy.query("123", "higher", "").is_err());
        // A maximum-bitrate legacy request can return ordinary lossless, never label it Hi-Res.
        let legacy = json!({"id":123,"code":200,"url":"https://example.invalid/a.flac","type":"flac","encodeType":"mp3","level":"lossless","br":1121663,"freeTrialInfo":null});
        assert_eq!(
            parse_source_data(&legacy, "123", "lossless").unwrap().2,
            "flac"
        );
        assert_eq!(
            parse_source_data(&legacy, "123", "hires")
                .unwrap_err()
                .to_string(),
            "NETEASE_QUALITY_UNAVAILABLE"
        );
        let unverified = json!({"id":123,"code":200,"url":"https://example.invalid/a.flac","type":"flac","br":999000});
        assert_eq!(
            parse_source_data(&unverified, "123", "lossless")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_QUALITY_UNVERIFIED"
        );
    }
    #[test]
    fn source_parser_checks_item_identity_quality_and_preview_entitlement() {
        let valid = json!({"id":123,"code":200,"url":"https://example.invalid/a.flac","type":"flac","level":"lossless"});
        assert_eq!(
            parse_source_data(&valid, "123", "lossless").unwrap().1,
            "lossless"
        );
        assert_eq!(
            parse_source_data(&valid, "456", "lossless")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_INVALID"
        );
        let preview = json!({"id":123,"url":"https://example.invalid/a.mp3","type":"mp3","level":"standard","freeTrialInfo":{"start":0}});
        assert_eq!(
            parse_source_data(&preview, "123", "standard")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_PREVIEW"
        );
        let downgrade =
            json!({"id":123,"url":"https://example.invalid/a.mp3","type":"mp3","level":"exhigh"});
        assert_eq!(
            parse_source_data(&downgrade, "123", "lossless")
                .unwrap_err()
                .to_string(),
            "NETEASE_QUALITY_UNAVAILABLE"
        );
        for (code, expected) in [
            (-103, "NETEASE_DOWNLOAD_UNAVAILABLE"),
            (-105, "NETEASE_DOWNLOAD_NOT_PERMITTED"),
        ] {
            let response = json!({"id":123,"code":code,"url":null,"level":null,"type":null});
            assert_eq!(
                parse_source_data(&response, "123", "exhigh")
                    .unwrap_err()
                    .to_string(),
                expected
            );
        }
        let item_error = json!({"id":123,"code":404,"url":null});
        assert_eq!(
            parse_source_data(&item_error, "123", "lossless")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_REJECTED"
        );
    }

    #[test]
    fn source_url_promotes_only_known_cdn_hosts_and_preserves_signed_components() {
        let promoted =
            normalize_source_url("http://m10.music.126.net/path/audio.flac?sign=a%2Fb&expires=123")
                .unwrap();
        assert_eq!(promoted.scheme(), "https");
        assert_eq!(promoted.host_str(), Some("m10.music.126.net"));
        assert_eq!(promoted.path(), "/path/audio.flac");
        assert_eq!(promoted.query(), Some("sign=a%2Fb&expires=123"));
        assert_eq!(
            normalize_source_url("https://cdn.example.invalid/audio.flac")
                .unwrap()
                .scheme(),
            "https"
        );
        assert_eq!(
            normalize_source_url("http://evil-music.126.net/audio.flac")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_INVALID"
        );
        assert_eq!(
            normalize_source_url("http://music.126.net.evil.invalid/audio.flac")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_INVALID"
        );
        assert_eq!(
            normalize_source_url("http://user@music.163.com/audio.flac")
                .unwrap_err()
                .to_string(),
            "NETEASE_SOURCE_INVALID"
        );
    }

    #[test]
    fn wrapped_login_status_requires_an_account_or_profile() {
        let response = json!({"data":{"code":200,"account":{"id":7},"profile":{"nickname":"A"}}});
        let body = response
            .get("data")
            .filter(|d| d.get("code").is_some())
            .unwrap_or(&response);
        assert_eq!(api_code(body).unwrap(), 200);
        assert!(
            body.get("account").is_some_and(|v| !v.is_null())
                || body.get("profile").is_some_and(|v| !v.is_null())
        );
        assert!(
            cookie_map(&merge_set_cookies(
                "MUSIC_U=old",
                ["MUSIC_U=new; Path=/".into()].into_iter()
            ))
            .contains_key("MUSIC_U")
        );
        assert_eq!(
            cookie_map(&anonymous_login_cookie(
                "MUSIC_U=old; __csrf=stale; NMTID=device; deviceId=abc"
            )),
            cookie_map("NMTID=device; deviceId=abc")
        );
    }

    #[tokio::test]
    #[ignore = "explicit opt-in: reads the local session and contacts NetEase"]
    async fn node_api_session_schema_diagnostic() {
        assert_eq!(
            std::env::var("MSR_SESSION_DIAGNOSTIC").as_deref(),
            Ok("1"),
            "explicit diagnostic opt-in required"
        );
        let app_data = PathBuf::from(std::env::var_os("APPDATA").expect("APPDATA is required"))
            .join("com.wisecirno.metal-scar-downloader");
        let session = read_private_session(&app_data.join("netease/session.json"))
            .unwrap()
            .unwrap();
        let runtime = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("resources/netease-api");
        let cache = app_data.join("netease/node-cache");

        let status = crate::node_api::call_at_paths(
            &runtime,
            &cache,
            "login_status",
            json!({"cookie":session.cookie}),
        )
        .await
        .unwrap();
        let status_body = status
            .body
            .get("data")
            .filter(|v| v.get("code").is_some())
            .unwrap_or(&status.body);
        let account_present = status_body.get("account").is_some_and(|v| !v.is_null());
        println!(
            "login_status code={:?} account_present={} vipType={:?}",
            status_body.get("code"),
            account_present,
            status_body
                .pointer("/profile/vipType")
                .or_else(|| status_body.pointer("/account/vipType"))
        );

        let catalog = crate::node_api::call_at_paths(
            &runtime,
            &cache,
            "artist_songs",
            json!({"id":"122546004","offset":0,"limit":1,"order":"hot","cookie":session.cookie}),
        )
        .await
        .unwrap();
        let songs = catalog
            .body
            .pointer("/songs")
            .and_then(Value::as_array)
            .expect("catalog songs missing");
        let id = songs
            .first()
            .and_then(|s| s.get("id"))
            .and_then(|v| {
                v.as_u64()
                    .map(|n| n.to_string())
                    .or_else(|| v.as_str().map(str::to_string))
            })
            .expect("catalog song id missing");
        println!("artist_songs code={:?}", catalog.body.get("code"));

        let detail_response = crate::node_api::call_at_paths(
            &runtime,
            &cache,
            "song_detail",
            json!({"ids":id,"cookie":session.cookie}),
        )
        .await
        .unwrap();
        let detail = detail_response
            .body
            .pointer("/songs/0")
            .unwrap_or(&Value::Null);
        println!(
            "song_detail code={:?} fee={:?} dlLevel={:?} maxBrLevel={:?}",
            detail_response.body.get("code"),
            detail.get("fee"),
            detail_response.body.pointer("/privileges/0/dlLevel"),
            detail_response.body.pointer("/privileges/0/maxBrLevel")
        );

        let cover = detail
            .pointer("/al/picUrl")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let cover_scheme = cover
            .and_then(|url| reqwest::Url::parse(url).ok())
            .map(|url| url.scheme().to_string());
        println!(
            "cover_available={} cover_scheme={:?}",
            cover.is_some(),
            cover_scheme
        );
        if std::env::var("MSR_AUDIO_DIAGNOSTIC").as_deref() == Ok("1") {
            let cover_url = cover
                .and_then(|url| reqwest::Url::parse(url).ok())
                .filter(|url| {
                    url.scheme() == "https"
                        && url.host_str().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none()
                })
                .unwrap_or_else(|| panic!("cover URL is not a valid HTTPS URL"));
            let client = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(std::time::Duration::from_secs(30))
                .build()
                .expect("cover client initialization failed");
            let response = client
                .get(cover_url)
                .send()
                .await
                .unwrap_or_else(|_| panic!("cover request failed"));
            assert!(
                response.status().is_success(),
                "cover request returned non-success status"
            );
            let content_type = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_ascii_lowercase();
            assert!(
                content_type.starts_with("image/"),
                "cover response was not an image"
            );
            let bytes = response
                .bytes()
                .await
                .unwrap_or_else(|_| panic!("cover response body failed"));
            let cover_bytes = bytes.len();
            let cover_fetch_ok = cover_bytes > 0;
            println!(
                "cover_bytes={} cover_fetch_ok={}",
                cover_bytes, cover_fetch_ok
            );
            assert!(cover_fetch_ok, "cover response was empty");
        }

        let lyric_response = crate::node_api::call_at_paths(
            &runtime,
            &cache,
            "lyric",
            json!({"id":id,"cookie":session.cookie}),
        )
        .await
        .unwrap();
        let has_lrc = lyric_response
            .body
            .pointer("/lrc/lyric")
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty());
        println!(
            "lyric code={:?} has_lrc={}",
            lyric_response.body.get("code"),
            has_lrc
        );

        for (api, level) in [
            (DownloadApi::V1, "lossless"),
            (DownloadApi::Legacy, "lossless"),
            (DownloadApi::V1, "hires"),
            (DownloadApi::Legacy, "hires"),
        ] {
            let response = crate::node_api::call_at_paths(
                &runtime,
                &cache,
                api.method(),
                api.query(&id, level, &session.cookie).unwrap(),
            )
            .await
            .unwrap();
            let item = response
                .body
                .pointer("/data/0")
                .or_else(|| response.body.get("data"))
                .unwrap_or(&Value::Null);
            let parsed_source = parse_source_data(item, &id, level).and_then(|(url, _, _)| {
                normalize_source_url(url).map(|normalized| (url, normalized))
            });
            let url_scheme = item
                .get("url")
                .and_then(Value::as_str)
                .and_then(|url| reqwest::Url::parse(url).ok())
                .map(|url| url.scheme().to_string());
            println!(
                "{} requested={} code={:?} item_code={:?} level={:?} format={:?} has_url={} url_scheme={:?} parse_ok={}",
                api.method(),
                level,
                response.body.get("code"),
                item.get("code"),
                item.get("level"),
                item.get("type").or_else(|| item.get("encodeType")),
                item.get("url")
                    .and_then(Value::as_str)
                    .is_some_and(|u| !u.is_empty()),
                url_scheme,
                parsed_source.is_ok()
            );
            if level == "lossless" && std::env::var("MSR_AUDIO_DIAGNOSTIC").as_deref() == Ok("1") {
                use tokio::io::AsyncWriteExt;

                struct AudioTemp {
                    path: PathBuf,
                    canonical: PathBuf,
                }
                impl Drop for AudioTemp {
                    fn drop(&mut self) {
                        if self.path.canonicalize().ok().as_ref() == Some(&self.canonical) {
                            let _ = fs::remove_file(&self.path);
                        }
                    }
                }

                let (_, source_url) =
                    parsed_source.unwrap_or_else(|_| panic!("source parsing failed"));
                let mut nonce = [0_u8; 16];
                getrandom::getrandom(&mut nonce).expect("temporary name generation failed");
                let temp_dir = std::env::temp_dir()
                    .canonicalize()
                    .expect("temporary directory resolution failed");
                let audio_path = temp_dir.join(format!("msr-audio-{}.tmp", hex::encode(nonce)));
                let client = reqwest::Client::builder()
                    .redirect(reqwest::redirect::Policy::none())
                    .timeout(std::time::Duration::from_secs(120))
                    .build()
                    .expect("audio client initialization failed");
                let mut download = client
                    .get(source_url)
                    .send()
                    .await
                    .unwrap_or_else(|_| panic!("audio request failed"));
                assert!(
                    download.status().is_success(),
                    "audio request returned non-success status"
                );
                let mut file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&audio_path)
                    .await
                    .expect("temporary audio file creation failed");
                let _cleanup = AudioTemp {
                    path: audio_path.clone(),
                    canonical: audio_path.clone(),
                };
                let mut audio_bytes = 0_u64;
                while let Some(chunk) = download
                    .chunk()
                    .await
                    .unwrap_or_else(|_| panic!("audio stream failed"))
                {
                    audio_bytes = audio_bytes
                        .checked_add(chunk.len() as u64)
                        .expect("audio byte count overflow");
                    file.write_all(&chunk)
                        .await
                        .expect("temporary audio write failed");
                }
                file.flush().await.expect("temporary audio flush failed");
                drop(file);
                let expected_size = item
                    .get("size")
                    .and_then(|size| size.as_u64().or_else(|| size.as_str()?.parse::<u64>().ok()))
                    .filter(|size| *size > 0);
                if let Some(expected_size) = expected_size {
                    assert_eq!(
                        audio_bytes, expected_size,
                        "downloaded size did not match source metadata"
                    );
                }
                let decode = tokio::time::timeout(
                    std::time::Duration::from_secs(120),
                    tokio::process::Command::new("ffmpeg")
                        .args(["-v", "error", "-xerror", "-i"])
                        .arg(&audio_path)
                        .args(["-f", "null", "-"])
                        .stdin(std::process::Stdio::null())
                        .stdout(std::process::Stdio::null())
                        .stderr(std::process::Stdio::piped())
                        .kill_on_drop(true)
                        .output(),
                )
                .await
                .expect("FFmpeg decode timed out")
                .unwrap_or_else(|_| panic!("FFmpeg could not be started"));
                let decode_ok = decode.status.success();
                println!("audio_bytes={} decode_ok={}", audio_bytes, decode_ok);
                assert!(decode_ok, "FFmpeg decode failed");
            }
        }
    }
}
