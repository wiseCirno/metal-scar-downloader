mod api;
mod config;
mod cover;
mod download;
mod download_control;
mod ffmpeg;
#[cfg(target_os = "macos")]
mod menu;
mod models;
mod netease;
mod node_api;
mod refresh;
#[cfg(windows)]
mod startup;

use models::SongDetail;

// 检查更新
#[tauri::command]
async fn load_latest_version() -> Result<String, String> {
    api::fetch_latest_version().await.map_err(|e| e.to_string())
}

// 网易云登录状态
#[tauri::command]
async fn netease_auth_status(app: tauri::AppHandle) -> netease::AuthResult<netease::AuthStatus> {
    netease::auth_status(&app).await
}

fn lock_auth(
    stage: netease::AuthStage,
) -> netease::AuthResult<tokio::sync::MutexGuard<'static, ()>> {
    config::SESSION_LOCK
        .try_lock()
        .map_err(|_| stage.error("NETEASE_BUSY"))
}

#[tauri::command]
async fn netease_send_captcha(
    app: tauri::AppHandle,
    phone: String,
    countrycode: String,
) -> netease::AuthResult<()> {
    let _guard = lock_auth(netease::AuthStage::SendSms)?;
    netease::close_verification(&app);
    netease::send_captcha(&app, &phone, &countrycode).await
}

#[tauri::command]
async fn netease_login(
    app: tauri::AppHandle,
    phone: String,
    countrycode: String,
    captcha: String,
) -> netease::AuthResult<netease::AuthStatus> {
    let _guard = lock_auth(netease::AuthStage::Login)?;
    netease::close_verification(&app);
    netease::login(&app, &phone, &countrycode, &captcha).await
}

#[tauri::command]
async fn netease_qr_start(app: tauri::AppHandle) -> netease::AuthResult<netease::QrCodeInfo> {
    let _guard = lock_auth(netease::AuthStage::QrKey)?;
    netease::close_verification(&app);
    netease::start_qr(&app).await
}

#[tauri::command]
async fn netease_qr_check(
    app: tauri::AppHandle,
    id: u32,
) -> netease::AuthResult<netease::QrStatus> {
    let _guard = lock_auth(netease::AuthStage::QrCheck)?;
    netease::close_verification(&app);
    netease::check_qr(&app, id).await
}

#[tauri::command]
async fn netease_qr_cancel(id: u32) {
    netease::cancel_qr(id).await;
}

#[tauri::command]
async fn netease_verify_in_app(app: tauri::AppHandle) -> netease::AuthResult<()> {
    let _guard = lock_auth(netease::AuthStage::VerifyWindow)?;
    netease::verify_in_app(&app).await
}

#[tauri::command]
async fn netease_close_verification(app: tauri::AppHandle) {
    netease::close_verification(&app);
}

#[tauri::command]
async fn netease_mobile_verification() -> netease::AuthResult<netease::MobileCode> {
    netease::mobile_verification().await
}

#[tauri::command]
async fn netease_open_verification(app: tauri::AppHandle) -> netease::AuthResult<()> {
    let _guard = lock_auth(netease::AuthStage::VerifyPage)?;
    netease::open_verification(&app).await
}

#[tauri::command]
async fn netease_verification_qr(app: tauri::AppHandle) -> netease::AuthResult<String> {
    let _guard = lock_auth(netease::AuthStage::VerifyQr)?;
    netease::verification_qr(&app).await
}

#[tauri::command]
async fn netease_verification_status(
    app: tauri::AppHandle,
) -> netease::AuthResult<netease::VerificationStatus> {
    let _guard = lock_auth(netease::AuthStage::VerifyStatus)?;
    netease::verification_status(&app).await
}

#[tauri::command]
async fn netease_logout(app: tauri::AppHandle) -> netease::AuthResult<bool> {
    let _guard = lock_auth(netease::AuthStage::ClearSession)?;
    netease::close_verification(&app);
    netease::logout(&app).await
}

// Expose typed preferences only. The webview must not open arbitrary stores
// under app_data_dir, including the private NetEase session.
#[tauri::command]
async fn get_app_config(app: tauri::AppHandle) -> Result<models::AppConfig, String> {
    config::load_app_config(&app)
        .await
        .map_err(|_| "CONFIG_LOAD".into())
}

#[tauri::command]
fn save_app_config(app: tauri::AppHandle, config: models::AppConfig) -> Result<(), String> {
    config::save_app_config(&app, config).map_err(|_| "CONFIG_SAVE".into())
}

// 检查 FFmpeg 版本
#[tauri::command]
async fn get_ffmpeg_version(app: tauri::AppHandle) -> Result<String, String> {
    let ffmpeg_path = ffmpeg::get_ffmpeg_path(&app).map_err(|e| e.to_string())?;
    ffmpeg::check_ffmpeg_version(&app, &ffmpeg_path)
        .await
        .map_err(|e| e.to_string())
}

// 下载 FFmpeg
#[tauri::command]
async fn download_ffmpeg(
    app: tauri::AppHandle,
    on_progress: tauri::ipc::Channel<ffmpeg::DownloadProgress>,
) -> Result<(), String> {
    ffmpeg::download_ffmpeg(&app, on_progress)
        .await
        .map_err(|e| e.to_string())
}

// 删除 FFmpeg
#[tauri::command]
async fn delete_ffmpeg(app: tauri::AppHandle) -> Result<(), String> {
    ffmpeg::delete_ffmpeg(&app).await.map_err(|e| e.to_string())
}

// 加载本地歌曲列表
#[tauri::command]
async fn load_local_music(app: tauri::AppHandle) -> Result<Vec<SongDetail>, String> {
    config::load_music_data(&app)
        .await
        .map_err(|e| e.to_string())
}

// 更新歌曲列表并保存完整信息到本地
#[tauri::command]
async fn refresh_music_list(app: tauri::AppHandle) -> Result<Vec<SongDetail>, String> {
    let _guard = config::SESSION_LOCK.lock().await;
    refresh::refresh_music_data(&app).await.map_err(|e| {
        let cause = e.root_cause().to_string();
        if cause.starts_with("NETEASE_")
            && cause.bytes().all(|b| b == b'_' || b.is_ascii_uppercase())
        {
            cause
        } else {
            e.to_string()
        }
    })
}

// 获取封面路径（本地存在则直接返回，不存在则下载）
#[tauri::command]
async fn get_cover(
    app: tauri::AppHandle,
    album_id: String,
    cover_url: String,
) -> Result<String, String> {
    let path = cover::get_cover_path(&app, &album_id, &cover_url)
        .await
        .map_err(|e| e.to_string())?;
    Ok(path.to_string_lossy().to_string())
}

// 下载歌曲
#[tauri::command]
async fn download_music(
    app: tauri::AppHandle,
    batch_id: String,
    song_ids: Option<Vec<String>>,
) -> Result<(usize, usize, usize), String> {
    use tauri::Manager;
    // Register before waiting for SESSION_LOCK: queued batches are cancellable.
    let batch = app
        .state::<download_control::Downloads>()
        .begin(&batch_id, song_ids.as_deref())
        .map_err(|e| e.to_string())?;
    let _guard = if let Some(ids) = song_ids.as_deref() {
        match batch
            .0
            .wait_before_start(ids, config::SESSION_LOCK.lock())
            .await
        {
            Some(guard) => guard,
            None => {
                let cancelled = batch.0.finish_initialization_failure(ids);
                for id in &cancelled {
                    download::emit_cancelled(&app, &batch_id, id, None);
                }
                return Ok((0, 0, cancelled.len()));
            }
        }
    } else {
        config::SESSION_LOCK.lock().await
    };
    download::download_music(&app, &batch_id, &batch.0, song_ids.as_deref())
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
async fn cancel_downloads(
    app: tauri::AppHandle,
    batch_id: String,
    song_ids: Option<Vec<String>>,
) -> Result<usize, String> {
    use tauri::Manager;
    app.state::<download_control::Downloads>()
        .cancel(&batch_id, song_ids.as_deref())
        .map_err(|e| e.to_string())
}

// 更新歌曲下载状态
#[tauri::command]
async fn set_download_status(
    app: tauri::AppHandle,
    song_id: String,
    downloaded: bool,
) -> Result<(), String> {
    let _guard = config::SESSION_LOCK.lock().await;
    let config = config::load_app_config(&app)
        .await
        .map_err(|e| e.to_string())?;
    let mut songs = config::load_music_data_for(&app, &config)
        .await
        .map_err(|e| e.to_string())?;

    if let Some(song) = songs.iter_mut().find(|s| s.id == song_id) {
        song.download = downloaded;
        config::save_music_data_for(&app, &config, &songs)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(())
}

// 批量更新所有歌曲下载状态
#[tauri::command]
async fn set_all_download_status(app: tauri::AppHandle, downloaded: bool) -> Result<usize, String> {
    let _guard = config::SESSION_LOCK.lock().await;
    let config = config::load_app_config(&app)
        .await
        .map_err(|e| e.to_string())?;
    let mut songs = config::load_music_data_for(&app, &config)
        .await
        .map_err(|e| e.to_string())?;

    if songs.is_empty() {
        return Ok(0);
    }

    let mut changed = 0;
    for song in &mut songs {
        if song.download != downloaded {
            song.download = downloaded;
            changed += 1;
        }
    }

    if changed > 0 {
        config::save_music_data_for(&app, &config, &songs)
            .await
            .map_err(|e| e.to_string())?;
    }

    Ok(changed)
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    let context = tauri::generate_context!();
    // Tauri creates configured windows before setup and panics on a WebView2
    // startup failure. On Windows create the same main window in setup so
    // we can recover, or show an actionable error in a native dialog.
    #[cfg(windows)]
    let context = startup::defer_main(context);
    tauri::Builder::default()
        .manage(download_control::Downloads::default())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_shell::init())
        .plugin(tauri_plugin_os::init())
        .setup(|_app| {
            #[cfg(windows)]
            if !startup::open_main(_app) {
                _app.handle().exit(1);
                return Ok(());
            }
            if let Ok(base) = netease::storage_dir(_app.handle()) {
                tauri::async_runtime::spawn_blocking(move || {
                    node_api::remove_legacy_runtimes(&base)
                });
            }
            #[cfg(target_os = "macos")]
            {
                let menu = menu::create_menu(_app)?;
                _app.set_menu(menu)?;
            }
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            load_latest_version,
            netease_auth_status,
            netease_send_captcha,
            netease_login,
            netease_qr_start,
            netease_qr_check,
            netease_qr_cancel,
            netease_verify_in_app,
            netease_close_verification,
            netease_open_verification,
            netease_mobile_verification,
            netease_verification_qr,
            netease_verification_status,
            netease_logout,
            get_app_config,
            save_app_config,
            load_local_music,
            refresh_music_list,
            get_cover,
            download_music,
            cancel_downloads,
            set_download_status,
            set_all_download_status,
            get_ffmpeg_version,
            download_ffmpeg,
            delete_ffmpeg,
        ])
        .build(context)
        .expect("error while building tauri application")
        .run(|_app, _event| {
            #[cfg(windows)]
            if matches!(_event, tauri::RunEvent::Exit) {
                startup::cleanup(_app);
            }
        });
}
