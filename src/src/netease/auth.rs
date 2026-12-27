//! Public authentication diagnostics contain only known labels and API codes.
//! Never forward a service message, verification URL, phone number or cookie.
use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthStage {
    Input,
    Preflight,
    SendSms,
    Login,
    QrKey,
    QrCreate,
    QrCheck,
    VerifyWindow,
    ReceiveSession,
    SaveSession,
    LoadSession,
    CheckSession,
    ClearSession,
    VerifyPage,
    MobilePage,
    VerifyQr,
    VerifyStatus,
}

#[derive(Debug, Serialize)]
pub struct AuthError {
    pub stage: AuthStage,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream_code: Option<i64>,
    pub verification_available: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub verification_page: bool,
}

pub type AuthResult<T> = std::result::Result<T, AuthError>;

impl std::fmt::Display for AuthError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.code)
    }
}
impl std::error::Error for AuthError {}

impl AuthStage {
    pub fn error(self, code: &'static str) -> AuthError {
        AuthError {
            stage: self,
            code,
            upstream_code: None,
            verification_available: false,
            verification_page: false,
        }
    }

    pub(super) fn wrap<T>(self, result: Result<T>) -> AuthResult<T> {
        result.map_err(|err| {
            self.error(match err.to_string().as_str() {
                "NETEASE_PHONE_INVALID" => "NETEASE_PHONE_INVALID",
                "NETEASE_API_UNAVAILABLE" => "NETEASE_API_UNAVAILABLE",
                "NETEASE_STORAGE" => "NETEASE_STORAGE",
                "NETEASE_PERMISSION" => "NETEASE_PERMISSION",
                "NETEASE_SESSION" => "NETEASE_SESSION",
                "NETEASE_NETWORK" => "NETEASE_NETWORK",
                "NETEASE_TIMEOUT" => "NETEASE_TIMEOUT",
                "NETEASE_DNS" => "NETEASE_DNS",
                "NETEASE_TLS" => "NETEASE_TLS",
                "NETEASE_RESPONSE" => "NETEASE_RESPONSE",
                _ => "NETEASE_AUTH_INTERNAL",
            })
        })
    }

    pub(super) fn rejected(self, code: i64, body: &Value) -> AuthError {
        let reason = rejection_reason(self, code, body);
        let mut error = self.error(reason);
        // The package's status field may just be a normalized transport status.
        // Preserve the signed business code, never the full payload.
        error.upstream_code = (-99999..=99999).contains(&code).then_some(code);
        error
    }
}

fn rejection_reason(stage: AuthStage, code: i64, body: &Value) -> &'static str {
    if matches!(stage, AuthStage::VerifyQr | AuthStage::VerifyStatus) && matches!(code, 301 | 401) {
        return "NETEASE_VERIFY_LOGIN";
    }
    let text = [
        "/message",
        "/msg",
        "/data/message",
        "/data/msg",
        "/data/blockText",
    ]
    .iter()
    .filter_map(|path| body.pointer(path)?.as_str())
    .collect::<Vec<_>>()
    .join(" ")
    .to_ascii_lowercase();
    let contains = |terms: &[&str]| terms.iter().any(|term| text.contains(term));
    if code == -462
        || body
            .pointer("/data/verifyToken")
            .is_some_and(Value::is_string)
        || contains(&[
            "安全验证",
            "二次验证",
            "完成验证",
            "操作验证",
            "滑块",
            "人机验证",
            "身份验证",
            "verify your identity",
        ])
    {
        return "NETEASE_VERIFICATION_REQUIRED";
    }
    if code == 429 || contains(&["频繁", "頻繁", "上限", "次数过多", "too many"]) {
        return "NETEASE_RATE_LIMIT";
    }
    if contains(&[
        "冻结",
        "封禁",
        "账号异常",
        "帐号异常",
        "账号受限",
        "帐号受限",
        "account locked",
    ]) {
        return "NETEASE_ACCOUNT_RESTRICTED";
    }
    if contains(&[
        "手机号码有误",
        "手机号有误",
        "手机号格式",
        "无效手机号",
        "invalid phone",
    ]) {
        return "NETEASE_PHONE_INVALID";
    }
    if stage == AuthStage::Login {
        if contains(&[
            "验证码已过期",
            "验证码过期",
            "验证码已失效",
            "验证码超时",
            "code expired",
        ]) {
            return "NETEASE_CAPTCHA_EXPIRED";
        }
        if contains(&[
            "验证码错误",
            "验证码不正确",
            "验证码有误",
            "验证码无效",
            "验证码不匹配",
            "invalid captcha",
        ]) {
            return "NETEASE_CAPTCHA_INVALID";
        }
    }
    if is_risk(code, body) || contains(&["风险", "风控", "高频", "异常操作", "操作异常"])
    {
        return "NETEASE_RISK_CONTROL";
    }
    match stage {
        AuthStage::SendSms => "NETEASE_CAPTCHA_SEND_FAILED",
        AuthStage::Login => "NETEASE_AUTH_FAILED",
        AuthStage::QrKey | AuthStage::QrCheck | AuthStage::QrCreate => "NETEASE_QR_FAILED",
        AuthStage::CheckSession => "NETEASE_AUTH_CHECK_FAILED",
        _ => "NETEASE_VERIFY_FAILED",
    }
}

// Verification is optional and always initiated by the user. Nothing here
// survives sign-out, a new login attempt or a process restart.
pub(super) struct Verification {
    query: Option<Value>,
    created: Instant,
    qr: Option<String>,
    page: Option<reqwest::Url>,
}

// Only a link issued for this challenge may be opened, never a URL supplied
// by the webview. Keep the signed URL out of errors, logs and clipboard text.
fn official_page(data: &Value) -> Option<reqwest::Url> {
    let raw = data.get("url")?.as_str()?;
    let token = data.get("verifyToken")?.as_str()?;
    if token.is_empty()
        || raw.len() > 8192
        || raw.chars().any(char::is_control)
        || !raw.starts_with("https://st.music.163.com/encrypt-pages?")
    {
        return None;
    }
    let url = reqwest::Url::parse(raw).ok()?;
    if url.fragment().is_some()
        || url.path() != "/encrypt-pages"
        || url.host_str() != Some("st.music.163.com")
    {
        return None;
    }
    let mut matched = false;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "verifyToken" if !matched && value == token => matched = true,
            "verifyId" | "verifyType" | "params" => {}
            _ => return None,
        }
    }
    matched.then_some(url)
}

fn field(value: &Value) -> Option<&Value> {
    match value {
        Value::String(s)
            if !s.is_empty() && s.len() <= 4096 && !s.chars().any(char::is_control) =>
        {
            Some(value)
        }
        Value::Number(n) if n.is_i64() => Some(value),
        _ => None,
    }
}

impl Verification {
    pub(super) fn from_response(body: &Value, cookie: &str) -> Option<Self> {
        let data = body.get("data")?;
        // The HTTPS page and the optional server QR endpoint are independent.
        let page = official_page(data);
        let query = Self::qr_query(data, cookie);
        if page.is_none() && query.is_none() {
            return None;
        }
        Some(Self {
            query,
            created: Instant::now(),
            qr: None,
            page,
        })
    }

    fn qr_query(data: &Value, cookie: &str) -> Option<Value> {
        let params = match data.get("params")? {
            Value::String(raw) => serde_json::from_str::<Value>(raw).ok()?,
            params => params.clone(),
        };
        Some(json!({
            "vid": field(&data["verifyId"])?,
            "type": field(&data["verifyType"])?,
            "token": field(&data["verifyToken"])?,
            "evid": field(&params["event_id"])?,
            "sign": field(&params["sign"])?,
            "cookie": cookie,
        }))
    }

    pub(super) fn has_qr(&self) -> bool {
        self.query.is_some()
    }

    pub(super) fn has_page(&self) -> bool {
        self.page.is_some()
    }

    fn mobile_code(&self) -> AuthResult<MobileCode> {
        use qrcodegen::{QrCode, QrCodeEcc};
        let stage = AuthStage::MobilePage;
        let page = self
            .page
            .as_ref()
            .filter(|_| self.created.elapsed() < PENDING_TTL)
            .ok_or_else(|| stage.error("NETEASE_VERIFY_EXPIRED"))?;
        // Encode the exact validated HTTPS URL offline. Do not rebuild the
        // query, create a new challenge or send this URL to an image service.
        let qr = QrCode::encode_binary(page.as_str().as_bytes(), QrCodeEcc::Medium)
            .map_err(|_| stage.error("NETEASE_MOBILE_QR_FAILED"))?;
        let rows = (0..qr.size())
            .map(|y| {
                (0..qr.size())
                    .map(|x| if qr.get_module(x, y) { '1' } else { '0' })
                    .collect::<String>()
            })
            .collect();
        let remaining = PENDING_TTL.saturating_sub(self.created.elapsed());
        Ok(MobileCode {
            rows,
            expires_in_ms: remaining.as_millis() as u64,
        })
    }

    fn parse_qr(&mut self, body: &Value) -> AuthResult<String> {
        let stage = AuthStage::VerifyQr;
        let code = stage.wrap(api_code(body))?;
        if code != 200 {
            return Err(stage.rejected(code, body));
        }
        let invalid = || stage.error("NETEASE_RESPONSE");
        let image = qr_image(stage, body)?;
        self.qr = Some(
            field(&body["data"]["qrCode"])
                .and_then(Value::as_str)
                .ok_or_else(invalid)?
                .to_owned(),
        );
        Ok(image)
    }
}

pub(super) fn qr_image(stage: AuthStage, body: &Value) -> AuthResult<String> {
    let invalid = || stage.error("NETEASE_RESPONSE");
    let image = body
        .pointer("/data/qrimg")
        .and_then(Value::as_str)
        .ok_or_else(invalid)?;
    let png = image
        .strip_prefix("data:image/png;base64,")
        .ok_or_else(invalid)?;
    if !png.starts_with("iVBORw0KGgo")
        || png.len() > 128 * 1024
        || !png
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"+/=".contains(&b))
    {
        return Err(invalid());
    }
    Ok(image.to_owned())
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum VerificationStatus {
    Waiting,
    Scanned,
    Verified,
}

fn parse_verification_status(body: &Value) -> AuthResult<VerificationStatus> {
    let stage = AuthStage::VerifyStatus;
    let code = stage.wrap(api_code(body))?;
    if code != 200 {
        return Err(stage.rejected(code, body));
    }
    let data = &body["data"];
    let number = |v: &Value| v.as_i64().or_else(|| v.as_str()?.parse().ok());
    match number(&data["detailReason"]) {
        Some(303) => return Err(stage.error("NETEASE_VERIFY_ACCOUNT")),
        Some(0) => {}
        None if data.get("detailReason").is_none() => {}
        _ => return Err(stage.error("NETEASE_VERIFY_FAILED")),
    }
    match number(&data["qrCodeStatus"]) {
        Some(0) => Ok(VerificationStatus::Waiting),
        Some(10) => Ok(VerificationStatus::Scanned),
        Some(20) => Ok(VerificationStatus::Verified),
        Some(21) => Err(stage.error("NETEASE_VERIFY_EXPIRED")),
        _ => Err(stage.error("NETEASE_RESPONSE")),
    }
}

#[derive(Serialize)]
pub struct MobileCode {
    rows: Vec<String>,
    expires_in_ms: u64,
}

pub async fn mobile_verification() -> AuthResult<MobileCode> {
    let state = SESSION_REQUEST.lock().await;
    state
        .verification
        .as_ref()
        .ok_or_else(|| AuthStage::MobilePage.error("NETEASE_VERIFY_EXPIRED"))?
        .mobile_code()
}

async fn verification_page(stage: AuthStage) -> AuthResult<reqwest::Url> {
    SESSION_REQUEST
        .lock()
        .await
        .verification
        .as_ref()
        .filter(|v| v.created.elapsed() < PENDING_TTL)
        .and_then(|v| v.page.clone())
        .ok_or_else(|| stage.error("NETEASE_VERIFY_EXPIRED"))
}

const VERIFY_WINDOW: &str = "netease-verify";

pub fn close_verification(app: &AppHandle) {
    use tauri::Manager;
    if let Some(window) = app.get_webview_window(VERIFY_WINDOW) {
        let _ = window.destroy();
    }
}

fn same_challenge(page: &reqwest::Url, target: &reqwest::Url) -> bool {
    let mut target = target.clone();
    target.set_fragment(None);
    target == *page
}

pub async fn verify_in_app(app: &AppHandle) -> AuthResult<()> {
    use tauri::{Manager, WebviewUrl, WebviewWindowBuilder, webview::NewWindowResponse};
    let stage = AuthStage::VerifyWindow;
    let failed = || stage.error("NETEASE_VERIFY_WINDOW_FAILED");
    let page = verification_page(stage).await?;
    if let Some(window) = app.get_webview_window(VERIFY_WINDOW) {
        window.unminimize().map_err(|_| failed())?;
        return window.set_focus().map_err(|_| failed());
    }
    let main = app.get_webview_window("main").ok_or_else(failed)?;
    // The app's capabilities only apply to `main`. Do not expose the URL
    // through IPC, inject scripts, or treat window closure as verification.
    WebviewWindowBuilder::new(app, VERIFY_WINDOW, WebviewUrl::External(page.clone()))
        .parent(&main)
        .map_err(|_| failed())?
        .title("网易云音乐安全验证")
        .inner_size(440., 640.)
        .min_inner_size(330., 420.)
        .center()
        .incognito(true)
        .devtools(false)
        .on_navigation(move |target| same_challenge(&page, target))
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false)
        .build()
        .map_err(|_| failed())?;
    Ok(())
}

pub async fn open_verification(app: &AppHandle) -> AuthResult<()> {
    use tauri_plugin_opener::OpenerExt;
    let stage = AuthStage::VerifyPage;
    let page = verification_page(stage).await?;
    app.opener()
        .open_url(page.as_str(), None::<String>)
        .map_err(|_| stage.error("NETEASE_VERIFY_PAGE_FAILED"))
}

pub async fn verification_qr(app: &AppHandle) -> AuthResult<String> {
    let mut state = SESSION_REQUEST.lock().await;
    let stage = AuthStage::VerifyQr;
    let challenge = state
        .verification
        .as_mut()
        .filter(|v| v.created.elapsed() < PENDING_TTL)
        .ok_or_else(|| stage.error("NETEASE_VERIFY_EXPIRED"))?;
    let query = challenge
        .query
        .clone()
        .ok_or_else(|| stage.error("NETEASE_VERIFY_FAILED"))?;
    let reply = stage.wrap(crate::node_api::call(app, "verify_getQr", query).await)?;
    challenge.parse_qr(&reply.body)
}

pub async fn verification_status(app: &AppHandle) -> AuthResult<VerificationStatus> {
    let mut state = SESSION_REQUEST.lock().await;
    let stage = AuthStage::VerifyStatus;
    let challenge = state
        .verification
        .as_ref()
        .filter(|v| v.created.elapsed() < PENDING_TTL && v.qr.is_some())
        .ok_or_else(|| stage.error("NETEASE_VERIFY_EXPIRED"))?;
    let request = challenge
        .query
        .as_ref()
        .ok_or_else(|| stage.error("NETEASE_VERIFY_FAILED"))?;
    let query = json!({"qr": challenge.qr, "cookie": request["cookie"]});
    let reply = stage.wrap(crate::node_api::call(app, "verify_qrcodestatus", query).await)?;
    let result = parse_verification_status(&reply.body);
    if matches!(result, Ok(VerificationStatus::Verified))
        || result
            .as_ref()
            .is_err_and(|err| err.code == "NETEASE_VERIFY_EXPIRED")
    {
        state.verification = None;
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn verification_window_is_limited_to_the_original_challenge() {
        let page =
            reqwest::Url::parse("https://st.music.163.com/encrypt-pages?verifyToken=test").unwrap();
        assert!(same_challenge(&page, &page));
        assert!(same_challenge(&page, &page.join("#verify").unwrap()));
        for other in [
            "orpheus://test",
            "tauri://localhost",
            "https://example.invalid",
            "http://st.music.163.com/encrypt-pages?verifyToken=test",
            "/redirect",
            "?verifyToken=other",
        ] {
            assert!(!same_challenge(&page, &page.join(other).unwrap()));
        }
    }

    #[test]
    fn verification_link_is_bound_to_the_official_origin_and_current_challenge() {
        let base = "https://st.music.163.com/encrypt-pages?verifyToken=safe";
        let page = |url: &str| official_page(&json!({"url":url,"verifyToken":"safe"}));
        assert!(page(&format!("{base}&verifyId=7&params=%7B%7D")).is_some());
        for url in [
            base.replace("https:", "http:"),
            base.replace("st.music.163.com", "st.music.163.com.example.invalid"),
            base.replace("encrypt-pages", "redirect"),
            base.replace("safe", "other"),
            format!("{base}&verifyToken=other"),
            format!("{base}&redirectUrl=https://example.invalid"),
            format!("{base}#section"),
        ] {
            assert!(page(&url).is_none());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn mobile_page_works_without_the_server_qr_and_expires_with_the_challenge() {
        let url = "https://st.music.163.com/encrypt-pages?params=%7B%22a%22%3A%22test%22%7D&verifyType=2&verifyId=4&verifyToken=fixture%2Bonly";
        let body = json!({"code":-462,"data":{"verifyToken":"fixture+only","url":url}});
        let challenge = Verification::from_response(&body, "").unwrap();
        assert!(challenge.has_page() && !challenge.has_qr());
        assert_eq!(challenge.page.as_ref().unwrap().as_str(), url);
        let image = challenge.mobile_code().unwrap();
        assert!(image.rows.len() >= 21 && image.rows.len() <= 177);
        assert!(
            image.rows.iter().all(|row| row.len() == image.rows.len()
                && row.bytes().all(|b| matches!(b, b'0' | b'1')))
        );
        assert!(!serde_json::to_string(&image).unwrap().contains("fixture"));
        assert_eq!(image.expires_in_ms, PENDING_TTL.as_millis() as u64);
        tokio::time::advance(PENDING_TTL).await;
        assert_eq!(
            challenge.mobile_code().err().unwrap().code,
            "NETEASE_VERIFY_EXPIRED"
        );
    }

    #[test]
    fn qr_generation_and_status_are_separate_from_login() {
        let mut request = Verification {
            query: Some(json!({})),
            created: Instant::now(),
            qr: None,
            page: None,
        };
        let denied = request.parse_qr(&json!({"code":301})).unwrap_err();
        assert_eq!(denied.stage, AuthStage::VerifyQr);
        assert_eq!(denied.code, "NETEASE_VERIFY_LOGIN");
        assert_eq!(denied.upstream_code, Some(301));
        assert!(request.parse_qr(&json!({"code":200,"data":{"qrimg":"https://example.invalid/","qrCode":"secret"}})).is_err());
        assert!(request.qr.is_none());
        let png = "data:image/png;base64,iVBORw0KGgo=";
        let image = request
            .parse_qr(&json!({"code":200,"data":{"qrimg":png,"qrCode":"secret","qrurl":"private"}}))
            .unwrap();
        assert_eq!(image, png);
        for (status, expected) in [
            (0, VerificationStatus::Waiting),
            (10, VerificationStatus::Scanned),
            (20, VerificationStatus::Verified),
        ] {
            assert_eq!(
                parse_verification_status(
                    &json!({"code":200,"data":{"qrCodeStatus":status,"detailReason":0}})
                )
                .unwrap(),
                expected
            );
        }
        for (status, reason, expected) in [
            (21, 0, "NETEASE_VERIFY_EXPIRED"),
            (0, 303, "NETEASE_VERIFY_ACCOUNT"),
            (20, 1, "NETEASE_VERIFY_FAILED"),
            (99, 0, "NETEASE_RESPONSE"),
        ] {
            let error = parse_verification_status(
                &json!({"code":200,"data":{"qrCodeStatus":status,"detailReason":reason}}),
            )
            .unwrap_err();
            assert_eq!(error.code, expected);
        }
    }
}
