//! QR sign-in is independent of SMS and the optional security check QR.
//! Only the rendered image and a local attempt number leave the backend.
use super::*;
use std::sync::atomic::{AtomicU32, Ordering};

const QR_TTL: Duration = Duration::from_secs(180);
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

pub(super) struct PendingQr {
    id: u32,
    created: Instant,
    key: String,
    cookie: String,
}

#[derive(Serialize)]
pub struct QrCodeInfo {
    id: u32,
    image: String,
    expires_in_ms: u64,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum QrStatus {
    Waiting,
    Scanned,
    Authorized { auth: AuthStatus },
}

fn expired() -> auth::AuthError {
    AuthStage::QrCheck.error("NETEASE_QR_EXPIRED")
}

fn anonymous_cookies(base: &str, response: &NodeResponse) -> String {
    merge_set_cookies(
        base,
        response.cookies.iter().cloned().chain(["MUSIC_U=".into()]),
    )
}

impl AuthState {
    fn current_qr(&mut self, id: u32) -> AuthResult<&mut PendingQr> {
        if self
            .qr
            .as_ref()
            .is_some_and(|q| q.id == id && q.created.elapsed() >= QR_TTL)
        {
            self.discard_qr(id);
        }
        self.qr.as_mut().filter(|q| q.id == id).ok_or_else(expired)
    }

    fn discard_qr(&mut self, id: u32) {
        if self.qr.as_ref().is_some_and(|q| q.id == id) {
            self.qr = None;
            self.verification = None;
        }
    }

    fn accept_qr_check(
        &mut self,
        dir: &Path,
        id: u32,
        response: NodeResponse,
    ) -> AuthResult<QrStatus> {
        let stage = AuthStage::QrCheck;
        let pending = self.current_qr(id)?;
        let code = stage.wrap(api_code(&response.body))?;
        if code == 803 {
            let cookie = pending.cookie.clone();
            // This code may be single-use even if persistence fails.
            self.discard_qr(id);
            let auth = save_login(dir, &cookie, response, self, code)?;
            return Ok(QrStatus::Authorized { auth });
        }
        let original = pending.cookie.clone();
        pending.cookie = anonymous_cookies(&original, &response);
        self.verification = None;
        match code {
            800 => {
                self.discard_qr(id);
                Err(auth::AuthError {
                    upstream_code: Some(800),
                    ..expired()
                })
            }
            801 => Ok(QrStatus::Waiting),
            802 => Ok(QrStatus::Scanned),
            _ => {
                // Preserve a -462 challenge for manual completion and a retry
                // with this same key. A generic 200 is never authorization.
                check_login_reply(stage, &response, &original, self)?;
                Err(stage.error("NETEASE_RESPONSE"))
            }
        }
    }
}

pub async fn start_qr(app: &AppHandle) -> AuthResult<QrCodeInfo> {
    let mut state = SESSION_REQUEST.lock().await;
    AuthStage::Preflight.wrap(storage_dir(app).and_then(|dir| prepare_login(&dir)))?;
    state.qr = None;
    state.verification = None;
    let stage = AuthStage::QrKey;
    let reply =
        stage.wrap(crate::node_api::call(app, "login_qr_key", json!({"cookie":""})).await)?;
    check_login_reply(stage, &reply, "", &mut state)?;
    let key = reply
        .body
        .pointer("/data/unikey")
        .and_then(Value::as_str)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 256
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
        })
        .ok_or_else(|| stage.error("NETEASE_RESPONSE"))?;
    let cookie = anonymous_cookies("", &reply);
    let created = Instant::now();
    let stage = AuthStage::QrCreate;
    let image = stage.wrap(
        crate::node_api::call(
            app,
            "login_qr_create",
            json!({"key":key,"cookie":cookie,"qrimg":true}),
        )
        .await,
    )?;
    check_login_reply(stage, &image, &cookie, &mut state)?;
    let image = auth::qr_image(stage, &image.body)?;
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let expires_in_ms = QR_TTL.saturating_sub(created.elapsed()).as_millis() as u64;
    state.qr = Some(PendingQr {
        id,
        created,
        key: key.to_owned(),
        cookie,
    });
    Ok(QrCodeInfo {
        id,
        image,
        expires_in_ms,
    })
}

pub async fn check_qr(app: &AppHandle, id: u32) -> AuthResult<QrStatus> {
    let stage = AuthStage::QrCheck;
    let dir = AuthStage::Preflight.wrap(storage_dir(app))?;
    let query = {
        let mut state = SESSION_REQUEST.lock().await;
        let pending = state.current_qr(id)?;
        json!({"key":pending.key,"cookie":pending.cookie})
    };
    // Cancellation must not queue behind a network call. Recheck the attempt
    // under the session mutex before accepting any late authorization.
    let reply = stage.wrap(crate::node_api::call(app, "login_qr_check", query).await)?;
    SESSION_REQUEST
        .lock()
        .await
        .accept_qr_check(&dir, id, reply)
}

pub async fn cancel_qr(id: u32) {
    SESSION_REQUEST.lock().await.discard_qr(id);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn attempt(id: u32) -> AuthState {
        AuthState {
            qr: Some(PendingQr {
                id,
                created: Instant::now(),
                key: "fixture-private".into(),
                cookie: "NMTID=first".into(),
            }),
            ..Default::default()
        }
    }

    fn reply(code: i64, header: &str) -> NodeResponse {
        NodeResponse {
            body: json!({"code":code}),
            cookies: vec![header.into()],
        }
    }

    #[test]
    fn qr_requires_phone_authorization_and_fresh_credentials() {
        let dir = super::super::session_tests::private_tempdir();
        let path = dir.path();
        prepare_login(path).unwrap();
        let mut state = attempt(1);
        let mut check = |code, cookie| state.accept_qr_check(path, 1, reply(code, cookie));
        assert!(matches!(
            check(801, "MUSIC_U=invalid"),
            Ok(QrStatus::Waiting)
        ));
        assert!(matches!(check(802, "NMTID=second"), Ok(QrStatus::Scanned)));
        assert_eq!(
            check(200, "MUSIC_U=invalid").unwrap_err().code,
            "NETEASE_RESPONSE"
        );
        assert!(read_session(path).unwrap().is_none());
        let missing = check(803, "MUSIC_U=; Max-Age=0").unwrap_err();
        assert_eq!(missing.stage, AuthStage::ReceiveSession);
        assert_eq!(missing.upstream_code, Some(803));
        assert!(read_session(path).unwrap().is_none());
        let mut state = attempt(2);
        let result = state
            .accept_qr_check(path, 2, reply(803, "MUSIC_U=authorized-secret; Path=/"))
            .unwrap();
        assert!(matches!(&result, QrStatus::Authorized {auth} if auth.logged_in));
        let output = serde_json::to_string(&result).unwrap();
        assert!(
            !output.contains("secret")
                && !output.contains("MUSIC_U")
                && !output.contains("fixture")
        );
        assert!(state.qr.is_none());
        let saved = read_session(path).unwrap().unwrap();
        assert!(saved.cookie.contains("MUSIC_U=authorized-secret"));
        assert!(saved.cookie.contains("NMTID=first"));
        #[cfg(windows)]
        assert!(
            !String::from_utf8_lossy(&fs::read(path.join("session.json")).unwrap())
                .contains("authorized-secret")
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancelled_expired_and_replaced_attempts_reject_late_authorization() {
        let dir = super::super::session_tests::private_tempdir();
        let mut state = attempt(2);
        state.discard_qr(1);
        assert!(
            state
                .accept_qr_check(dir.path(), 1, reply(803, "MUSIC_U=late"))
                .is_err()
        );
        assert!(state.current_qr(2).is_ok());
        tokio::time::advance(QR_TTL).await;
        assert!(
            state
                .accept_qr_check(dir.path(), 2, reply(803, "MUSIC_U=late"))
                .is_err()
        );
        let mut state = attempt(3);
        assert_eq!(
            state
                .accept_qr_check(dir.path(), 3, reply(800, ""))
                .unwrap_err()
                .upstream_code,
            Some(800)
        );
        assert!(state.qr.is_none());
        let mut state = attempt(4);
        state.discard_qr(4);
        assert!(
            state
                .accept_qr_check(dir.path(), 4, reply(803, "MUSIC_U=late"))
                .is_err()
        );
        assert!(read_session(dir.path()).unwrap().is_none());
    }

    #[test]
    fn qr_security_check_pauses_without_replacing_the_login_key() {
        let dir = super::super::session_tests::private_tempdir();
        let mut state = attempt(5);
        let challenge = NodeResponse {
            body: json!({"code":-462,"data":{"verifyToken":"private","url":"https://st.music.163.com/encrypt-pages?verifyToken=private"}}),
            cookies: vec!["NMTID=rotated".into(), "MUSIC_U=invalid".into()],
        };
        let error = state.accept_qr_check(dir.path(), 5, challenge).unwrap_err();
        assert_eq!(error.stage, AuthStage::QrCheck);
        assert_eq!(error.upstream_code, Some(-462));
        assert!(error.verification_page);
        assert!(!serde_json::to_string(&error).unwrap().contains("private"));
        let retry = state.current_qr(5).unwrap();
        assert_eq!(retry.cookie, "NMTID=rotated");
        assert_eq!(retry.key, "fixture-private");
        assert!(matches!(
            state.accept_qr_check(dir.path(), 5, reply(802, "")),
            Ok(QrStatus::Scanned)
        ));
        assert!(state.verification.is_none());
        assert!(read_session(dir.path()).unwrap().is_none());
    }
}
