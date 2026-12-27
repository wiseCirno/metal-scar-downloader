//! Recovery for WebView2 startup on Windows. Only the browser profile may
//! be temporary. App settings, DPAPI sessions and the music cache stay put.
use tauri::{App, Context, Manager, WebviewWindowBuilder, Wry};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

struct RecoveryProfile(tempfile::TempDir);

// Tauri can exit without dropping managed state. Only clean the unique
// profile we created for this run, allowing WebView2 time to release files.
pub(super) fn cleanup(app: &tauri::AppHandle) {
    let Some(profile) = app.try_state::<RecoveryProfile>() else {
        return;
    };
    for delay_ms in [50, 100, 200, 400] {
        std::thread::sleep(std::time::Duration::from_millis(delay_ms));
        match std::fs::remove_dir_all(profile.0.path()) {
            Ok(()) => return,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => return,
            Err(_) => continue,
        }
    }
}

pub(super) fn defer_main(mut context: Context<Wry>) -> Context<Wry> {
    if let Some(main) = context
        .config_mut()
        .app
        .windows
        .iter_mut()
        .find(|w| w.label == "main")
    {
        main.create = false;
    }
    context
}

// Wry wraps the HRESULT in a platform-specific error. Extract only the
// numeric code, never file paths, WebView arguments or URLs.
fn hresult(message: &str) -> Option<u32> {
    let code = message.split_once("0x")?.1.get(..8)?;
    u32::from_str_radix(code, 16).ok()
}

fn profile_error(error: &tauri::Error) -> bool {
    match error {
        tauri::Error::Io(err) => err.kind() == std::io::ErrorKind::PermissionDenied,
        tauri::Error::Runtime(_) => matches!(
            hresult(&error.to_string()),
            Some(0x800700aa | 0x80070005 | 0x80070020 | 0x8000ffff)
        ),
        _ => false,
    }
}

fn show_error(code: Option<u32>) {
    let code = code
        .map(|v| format!("0x{v:08X}"))
        .unwrap_or_else(|| "WEBVIEW_INIT".to_owned());
    let message = format!(
        "无法创建主窗口（WebView2，{code}）。\n\n请关闭其他下载器窗口，将程序解压到可写的本地文件夹后重试，并检查 WebView2 运行时。\n无需删除登录凭据或曲库。"
    );
    let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
    // SAFETY: the text and caption are NUL-terminated UTF-16 and remain
    // valid throughout this synchronous call. No WebView is needed.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            windows_sys::w!("铁痕电台下载器"),
            MB_OK | MB_ICONERROR,
        );
    }
}

pub(super) fn open_main(app: &App) -> bool {
    let Some(config) = app.config().app.windows.iter().find(|w| w.label == "main") else {
        show_error(None);
        return false;
    };
    let builder = || WebviewWindowBuilder::from_config(app.handle(), config);
    let Err(error) = builder().and_then(|window| window.build()) else {
        return true;
    };
    let code = hresult(&error.to_string());
    eprintln!("Main window initialization failed: {code:X?}");
    if profile_error(&error) {
        // Try a private, newly created browser folder. A portable launch
        // may only have write access next to the executable.
        let parent = std::env::current_exe()
            .ok()
            .and_then(|p| p.parent().map(std::path::Path::to_owned));
        for root in std::iter::once(std::env::temp_dir()).chain(parent) {
            let Ok(profile) = tempfile::Builder::new()
                .prefix(".msr-webview-")
                .tempdir_in(root)
            else {
                continue;
            };
            let result = builder().and_then(|window| {
                window
                    .data_directory(profile.path().to_owned())
                    .incognito(true)
                    .build()
            });
            if result.is_ok() {
                app.manage(RecoveryProfile(profile));
                return true;
            }
        }
    }
    show_error(code);
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_only_the_numeric_webview_error() {
        assert_eq!(
            hresult("WindowsError(Error { code: HRESULT(0x800700AA), message: hidden })"),
            Some(0x800700aa)
        );
        assert_eq!(hresult("HRESULT(0x80070005)"), Some(0x80070005));
        assert_eq!(hresult("unknown 0x1234"), None);
        assert_eq!(hresult("no result"), None);
    }
}
