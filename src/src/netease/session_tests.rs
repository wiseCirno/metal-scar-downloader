use super::*;

pub(super) fn private_tempdir() -> tempfile::TempDir {
    // System temporary directories may grant access to other users.
    #[cfg(windows)]
    {
        tempfile::tempdir_in(std::env::var_os("USERPROFILE").unwrap()).unwrap()
    }
    #[cfg(not(windows))]
    {
        tempfile::tempdir().unwrap()
    }
}

fn reply(body: Value, headers: &[&str]) -> NodeResponse {
    NodeResponse {
        body,
        cookies: headers.iter().map(|s| s.to_string()).collect(),
    }
}

fn test_session() -> Session {
    Session {
        cookie: "MUSIC_U=fixture-old".into(),
        nickname: "A".into(),
        needs_migration: false,
    }
}

#[tokio::test]
async fn login_restart_rotate_and_logout_without_real_credentials() {
    let temp = private_tempdir();
    let dir = temp.path().canonicalize().unwrap();
    let path = dir.join("session.json");
    fs::write(dir.join("pending.json"), "old challenge").unwrap();
    let status = finish_login(
        &dir, "MUSIC_U=stale; MUSIC_A=guest; __csrf=stale; deviceId=abc",
        reply(
            json!({"code":200,"profile":{"nickname":"A"},"cookie":"MUSIC_U=fixture-new==; Path=/; Max-Age=900; SameSite=Lax; __csrf=one"}),
            &["MUSIC_U=fixture-new==; Path=/; HttpOnly", "__csrf=one; Path=/"],
        ), &mut AuthState::default()
    ).unwrap();
    assert!(status.logged_in);
    assert_eq!(
        serde_json::to_value(status).unwrap(),
        json!({"logged_in":true,"nickname":"A"})
    );
    assert!(!dir.join("pending.json").exists());
    let stored = fs::read_to_string(&path).unwrap();
    assert!(!stored.contains("phone"));
    #[cfg(windows)]
    {
        assert!(stored.contains("dpapi"));
        assert!(!stored.contains("fixture-new"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
    }

    // Re-read from disk exactly as a fresh app instance would.
    let restored = read_session(&dir).unwrap().unwrap();
    assert_eq!(
        restored.cookie,
        "MUSIC_U=fixture-new==; __csrf=one; deviceId=abc"
    );
    let status = verify_status(
        &dir,
        &restored,
        reply(
            json!({"data":{"code":200,"account":{"id":7},"profile":{"nickname":"B"}}}),
            &["MUSIC_U=fixture-rotated; Secure", "__csrf=two; Path=/"],
        ),
    )
    .unwrap();
    assert!(status.logged_in);
    assert_eq!(status.nickname, "B");
    let updated = read_private_session(&path).unwrap().unwrap();
    assert_eq!(updated.nickname, "B");
    assert_eq!(
        updated.cookie,
        "MUSIC_U=fixture-rotated; __csrf=two; deviceId=abc"
    );
    let confirmed = logout_from(&dir, |cookie| {
        assert_eq!(cookie, updated.cookie);
        assert!(!path.exists(), "must delete local credentials first");
        async { Ok(reply(json!({"code":200}), &[])) }
    })
    .await
    .unwrap();
    assert!(confirmed);
    assert!(read_private_session(&path).unwrap().is_none());
    assert!(
        logout_from(&dir, |_| async { panic!("no second remote call") })
            .await
            .unwrap()
    );
}

#[test]
fn catalog_uses_current_login_without_changing_it_on_rejection() {
    let dir = private_tempdir();
    let path = dir.path().join("session.json");
    assert_eq!(catalog_cookie(dir.path()).unwrap(), "");
    write_private_session(&path, &test_session()).unwrap();
    let before = fs::read(&path).unwrap();
    let cookie = catalog_cookie(dir.path()).unwrap();
    for (method, expected) in [
        ("artist_songs", "NETEASE_CATALOG_VERIFICATION"),
        ("album", "NETEASE_ALBUM_VERIFICATION"),
    ] {
        let query = call_query(&cookie, json!({"id":"123"}));
        assert_eq!(query["cookie"], "MUSIC_U=fixture-old");
        assert_eq!(
            check_catalog_response(
                method,
                &json!({"code":-462, "data":{"verifyToken":"secret"}})
            )
            .unwrap_err()
            .to_string(),
            expected
        );
        assert_eq!(fs::read(&path).unwrap(), before);
    }
    fs::remove_file(path).unwrap();
    assert_eq!(catalog_cookie(dir.path()).unwrap(), "");
}

#[test]
fn netease_rejections_are_specific_and_never_forward_credentials() {
    for (body, reason, number) in [
        (
            json!({"code":"-462", "message":"需要验证"}),
            "NETEASE_VERIFICATION_REQUIRED",
            -462,
        ),
        (
            json!({"code":400,"message":"请求过于频繁"}),
            "NETEASE_RATE_LIMIT",
            400,
        ),
        (
            json!({"code":502,"data":{"msg":"验证码过期"}}),
            "NETEASE_CAPTCHA_EXPIRED",
            502,
        ),
        (
            json!({"code":502,"msg":"验证码错误"}),
            "NETEASE_CAPTCHA_INVALID",
            502,
        ),
        (
            json!({"code":200,"data":{"code":581,"msg":"帐号异常"}}),
            "NETEASE_ACCOUNT_RESTRICTED",
            581,
        ),
        (
            json!({"code":400,"msg":"unknown"}),
            "NETEASE_AUTH_FAILED",
            400,
        ),
        (json!({"code":502}), "NETEASE_AUTH_FAILED", 502),
        (
            json!({"code":-123,"msg":"MUSIC_U=fixture; phone=123456; sms=000001"}),
            "NETEASE_AUTH_FAILED",
            -123,
        ),
    ] {
        let mut state = AuthState::default();
        let error = check_login_reply(
            AuthStage::Login,
            &reply(body, &["MUSIC_U=fixture"]),
            "",
            &mut state,
        )
        .unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            json!({
                "stage":"login","code":reason,"upstream_code":number,"verification_available":false
            })
        );
    }
    let mut state = AuthState::default();
    let error = remember_sms(
        &mut state,
        "123456",
        "86",
        reply(json!({"code":200,"data":false}), &[]),
    )
    .unwrap_err();
    assert_eq!(error.stage, AuthStage::SendSms);
    assert!(state.sms.is_none());
    let error = AuthStage::Preflight
        .wrap::<()>(Err(anyhow!("private path and phone=123456")))
        .unwrap_err();
    assert_eq!(
        serde_json::to_value(error).unwrap(),
        json!({
            "stage":"preflight", "code":"NETEASE_AUTH_INTERNAL", "verification_available":false
        })
    );
}

#[test]
fn distinguish_receiving_credentials_from_saving_them() {
    let temp = private_tempdir();
    let dir = temp.path();
    let mut state = AuthState::default();
    let missing = finish_login(dir, "", reply(json!({"code":200}), &[]), &mut state).unwrap_err();
    assert_eq!(missing.stage, AuthStage::ReceiveSession);
    assert_eq!(missing.upstream_code, Some(200));
    fs::create_dir(dir.join("session.json")).unwrap();
    let locked = finish_login(
        dir,
        "",
        reply(json!({"code":200}), &["MUSIC_U=fixture"]),
        &mut state,
    )
    .unwrap_err();
    assert_eq!(locked.stage, AuthStage::SaveSession);
    assert_eq!(locked.code, "NETEASE_STORAGE");
}

#[tokio::test]
async fn logout_then_login_uses_only_the_new_sms_challenge() {
    let temp = private_tempdir();
    let dir = temp.path();
    let mut state = AuthState::default();
    write_private_session(&dir.join("session.json"), &test_session()).unwrap();
    assert!(
        logout_from(dir, |cookie| async move {
            assert_eq!(cookie, "MUSIC_U=fixture-old");
            Ok(reply(json!({"code":200}), &[]))
        })
        .await
        .unwrap()
    );
    assert!(read_session(dir).unwrap().is_none());
    remember_sms(
        &mut state,
        "123456",
        "86",
        reply(
            json!({"code":200}),
            &[
                "MUSIC_U=stale; Path=/",
                "MUSIC_A=fresh-guest; HttpOnly",
                "__csrf=fresh; Secure",
                "NMTID=new",
            ],
        ),
    )
    .unwrap();
    assert_eq!(
        state.login_cookie("123456", "1").unwrap_err().code,
        "NETEASE_SMS_MISMATCH"
    );
    assert_eq!(
        state.login_cookie("654321", "86").unwrap_err().code,
        "NETEASE_SMS_MISMATCH"
    );
    let pending = state.login_cookie("123456", "86").unwrap();
    assert_eq!(pending, "MUSIC_A=fresh-guest; NMTID=new; __csrf=fresh");
    let failed = finish_login(
        dir,
        &pending,
        reply(json!({"code":400,"msg":"验证码错误"}), &[]),
        &mut state,
    );
    assert!(failed.is_err() && read_session(dir).unwrap().is_none());
    assert_eq!(state.login_cookie("123456", "86").unwrap(), pending);
    let check = finish_login(
        dir,
        &pending,
        reply(
            json!({"code":-462}),
            &["__csrf=rotated", "NMTID=next", "MUSIC_U=must-not-be-used"],
        ),
        &mut state,
    )
    .unwrap_err();
    assert_eq!(check.code, "NETEASE_VERIFICATION_REQUIRED");
    assert!(read_session(dir).unwrap().is_none());
    let pending = state.login_cookie("123456", "86").unwrap();
    assert_eq!(pending, "MUSIC_A=fresh-guest; NMTID=next; __csrf=rotated");
    let second = finish_login(
        dir,
        &pending,
        reply(json!({"code":200}), &["MUSIC_U=second", "__csrf=second"]),
        &mut state,
    )
    .unwrap();
    assert!(second.logged_in && state.sms.is_none() && state.verification.is_none());
    assert_eq!(
        read_session(dir).unwrap().unwrap().cookie,
        "MUSIC_U=second; NMTID=next; __csrf=second"
    );
}

#[test]
fn extra_verification_requires_complete_parameters_and_exposes_only_a_flag() {
    let mut state = AuthState::default();
    let mut body = json!({"code":-462,"data":{
        "verifyId":1, "verifyType":2, "verifyToken":"private-token",
        "params":{"event_id":"event","sign":"private-sign"},"verifyUrl":"https://example.invalid/?secret=1"
    }});
    for params in [
        body["data"]["params"].clone(),
        Value::String(body["data"]["params"].to_string()),
    ] {
        body["data"]["params"] = params;
        let error = check_login_reply(AuthStage::Login, &reply(body.clone(), &[]), "", &mut state)
            .unwrap_err();
        assert_eq!(
            serde_json::to_value(error).unwrap(),
            json!({
                "stage":"login","code":"NETEASE_VERIFICATION_REQUIRED","upstream_code":-462,"verification_available":true
            })
        );
        assert!(state.verification.is_some());
    }
    body["data"]["url"] =
        json!("https://st.music.163.com/encrypt-pages?verifyToken=private-token&params=test");
    let error =
        check_login_reply(AuthStage::Login, &reply(body.clone(), &[]), "", &mut state).unwrap_err();
    assert!(error.verification_page);
    assert!(
        !serde_json::to_string(&error)
            .unwrap()
            .contains("private-token")
    );
    body["data"]["verifyToken"] = Value::Null;
    let error = check_login_reply(AuthStage::Login, &reply(body, &[]), "", &mut state).unwrap_err();
    assert!(!error.verification_available && state.verification.is_none());
}

#[test]
fn legacy_login_is_migrated_only_on_valid_status() {
    let temp = private_tempdir();
    let path = temp.path().join("session.json");
    let legacy = r#"{"cookie":"MUSIC_U=fixture-old; Path=/; Max-Age=3600; Secure","phone":"old-number","nickname":"A"}"#;
    fs::write(&path, legacy).unwrap();
    let session = read_private_session(&path).unwrap().unwrap();
    assert_eq!(session.cookie, "MUSIC_U=fixture-old");
    for (body, error) in [
        (json!({"code":503}), "NETEASE_RISK_CONTROL"),
        (
            json!({"code":500,"data":{"code":200,"account":null}}),
            "NETEASE_AUTH_CHECK_FAILED",
        ),
        (json!({"data":{"code":200}}), "NETEASE_RESPONSE"),
        (
            json!({"data":{"code":200,"account":false}}),
            "NETEASE_RESPONSE",
        ),
    ] {
        let result = verify_status(temp.path(), &session, reply(body, &["MUSIC_U=; Max-Age=0"]));
        assert_eq!(result.unwrap_err().to_string(), error);
        assert_eq!(fs::read_to_string(&path).unwrap(), legacy);
    }
    let valid = reply(json!({"code":"200","account":{"id":7}}), &[]);
    let status = verify_status(temp.path(), &session, valid).unwrap();
    assert!(status.logged_in);
    assert_eq!(status.nickname, "A");
    let migrated = fs::read_to_string(&path).unwrap();
    assert!(!migrated.contains("old-number"));
    #[cfg(windows)]
    assert!(!migrated.contains("fixture-old"));
    assert!(
        !read_private_session(&path)
            .unwrap()
            .unwrap()
            .needs_migration
    );
}

#[test]
fn confirmed_expiry_clears_the_saved_session() {
    let temp = private_tempdir();
    let path = temp.path().join("session.json");
    for response in [
        reply(json!({"code":301}), &[]),
        reply(json!({"data":{"code":"401"}}), &[]),
        reply(
            json!({"data":{"code":200,"profile":null,"account":null}}),
            &[],
        ),
        reply(
            json!({"code":200,"profile":{"userId":42}}),
            &["MUSIC_U=revoked; Max-Age=0"],
        ),
    ] {
        fs::write(&path, "fixture").unwrap();
        assert!(
            !verify_status(temp.path(), &test_session(), response)
                .unwrap()
                .logged_in
        );
        assert!(!path.exists());
    }
    fs::write(&path, "fixture").unwrap();
    let result = check_response(
        temp.path(),
        Some(&test_session()),
        reply(json!({"code":401}), &[]),
        "unused",
    );
    assert_eq!(result.unwrap_err().to_string(), "NETEASE_AUTH_REQUIRED");
    assert!(!path.exists());
}

#[tokio::test]
async fn logout_survives_corrupt_oversize_and_offline_sessions() {
    let temp = private_tempdir();
    let dir = temp.path();
    let path = dir.join("session.json");
    let orphan = dir.join("session-0123456789abcdef0123456789abcdef.tmp");
    let unrelated = dir.join("session-other.tmp");
    fs::write(&unrelated, "keep").unwrap();
    for bytes in [b"invalid".to_vec(), vec![0; MAX_SESSION_BYTES as usize + 1]] {
        fs::write(&path, bytes).unwrap();
        fs::write(dir.join("pending.json"), "fixture").unwrap();
        fs::write(&orphan, "fixture").unwrap();
        let confirmed = logout_from(dir, |_| async {
            panic!("never forward invalid credentials")
        })
        .await
        .unwrap();
        assert!(!confirmed);
        assert!(!path.exists() && !dir.join("pending.json").exists() && !orphan.exists());
        assert!(unrelated.is_file());
    }
    fs::write(&path, serde_json::to_vec(&test_session()).unwrap()).unwrap();
    let confirmed = logout_from(dir, |_| async { bail!("NETEASE_NETWORK") })
        .await
        .unwrap();
    assert!(!confirmed && !path.exists());
}

#[test]
fn failed_or_incomplete_login_cannot_overwrite_existing_credentials() {
    let temp = private_tempdir();
    let path = temp.path().join("session.json");
    fs::write(&path, "unchanged").unwrap();
    for (response, error) in [
        (
            reply(json!({"code":502,"msg":"验证码错误"}), &[]),
            "NETEASE_CAPTCHA_INVALID",
        ),
        (reply(json!({"code":405}), &[]), "NETEASE_RISK_CONTROL"),
        (
            reply(json!({"code":200}), &["NMTID=attr"]),
            "NETEASE_SESSION",
        ),
        (
            reply(
                json!({"code":200,"cookie":"MUSIC_U=stale"}),
                &["MUSIC_U=; Path=/"],
            ),
            "NETEASE_SESSION",
        ),
    ] {
        let result = finish_login(
            temp.path(),
            "MUSIC_U=stale",
            response,
            &mut AuthState::default(),
        );
        assert_eq!(result.unwrap_err().to_string(), error);
    }
    let too_big = Session {
        nickname: "x".repeat(MAX_SESSION_BYTES as usize),
        ..test_session()
    };
    assert_eq!(
        write_private_session(&path, &too_big)
            .unwrap_err()
            .to_string(),
        "NETEASE_STORAGE"
    );
    assert_eq!(fs::read_to_string(&path).unwrap(), "unchanged");
    assert_eq!(fs::read_dir(temp.path()).unwrap().count(), 1);
}

#[tokio::test(start_paused = true)]
async fn cookie_attributes_deletions_and_challenge_scope() {
    let cookie = merge_set_cookies(
        "a=old; b=old; c=old; d=old",
        [
            "a=; Path=/",
            "b=x; Max-Age=-1",
            "c=expired; Expires=Thu, 01 Jan 1970 00:00:00 GMT",
            "d=padded==; Expires=Thu, 01 Jan 1970 00:00:00 GMT; Max-Age=30",
            "e=x\r\nInjected: bad",
        ]
        .into_iter()
        .map(str::to_string),
    );
    assert_eq!(cookie, "d=padded==");
    let pending = PendingLogin {
        phone: "123456".into(),
        countrycode: "86".into(),
        created: Instant::now(),
        cookie,
    };
    assert!(pending.matches("123456", "86"));
    assert!(!pending.matches("123456", "1"));
    assert!(!pending.matches("654321", "86"));
    tokio::time::advance(PENDING_TTL - Duration::from_millis(1)).await;
    assert!(pending.matches("123456", "86"));
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(!pending.matches("123456", "86"));
}

#[tokio::test]
async fn logout_reports_failed_deletion_and_still_clears_other_files() {
    let temp = private_tempdir();
    let dir = temp.path();
    prepare_login(dir).unwrap();
    assert_eq!(fs::read_dir(dir).unwrap().count(), 0);
    fs::create_dir(dir.join("session.json")).unwrap();
    let pending = dir.join("pending.json");
    let orphan = dir.join("session-0123456789abcdef0123456789abcdef.tmp");
    fs::write(&pending, "fixture").unwrap();
    fs::write(&orphan, "fixture").unwrap();
    let result = logout_from(dir, |_| async { panic!("no valid session") }).await;
    assert!(result.is_err());
    assert!(!pending.exists() && !orphan.exists());
    assert!(dir.join("session.json").is_dir());
    assert_eq!(
        storage_error(std::io::ErrorKind::PermissionDenied.into()).to_string(),
        "NETEASE_PERMISSION"
    );
}
