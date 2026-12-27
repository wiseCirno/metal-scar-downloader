use crate::models::{AppConfig, SongDetail};
use anyhow::{Context, Result};
use serde_json::{Map, Value, from_str, from_value, to_string_pretty};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use tauri::{AppHandle, Manager};
use tokio::sync::Mutex;

pub static SESSION_LOCK: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

pub(crate) fn app_data_dir(app: &AppHandle) -> Result<PathBuf> {
    app.path().app_data_dir().context("无法访问应用目录")
}

// Keep the previous store's on-disk format. Reading preferences must work in
// read-only profiles and must not expose other keys to the webview.
fn read_store(dir: &Path) -> Result<Map<String, Value>> {
    match fs::read(dir.join("config.json")) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(error) => Err(error.into()),
    }
}

fn read_config(dir: &Path) -> Result<AppConfig> {
    let value = read_store(dir)?
        .remove("app_config")
        .filter(|v| !v.is_null());
    let config: AppConfig = value.map(from_value).transpose()?.unwrap_or_default();
    Ok(normalize_app_config(config))
}

pub async fn load_app_config(app: &AppHandle) -> Result<AppConfig> {
    read_config(&app_data_dir(app)?)
}

fn normalize_app_config(mut config: AppConfig) -> AppConfig {
    if !matches!(
        config.audio_quality.as_str(),
        "standard" | "exhigh" | "lossless" | "hires"
    ) {
        config.audio_quality = "exhigh".into();
    }
    if !valid_artist(&config.netease_artist_id) {
        config.netease_artist_id = AppConfig::default().netease_artist_id;
    }
    config.artist_separator = config.normalized_artist_separator().to_string();
    config
}

pub fn save_app_config(app: &AppHandle, config: AppConfig) -> Result<()> {
    write_config(&app_data_dir(app)?, config)
}

fn write_config(dir: &Path, config: AppConfig) -> Result<()> {
    let mut store = read_store(dir)?;
    store.insert(
        "app_config".into(),
        serde_json::to_value(normalize_app_config(config))?,
    );
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer_pretty(&mut temp, &store)?;
    temp.as_file().sync_all()?;
    temp.persist(dir.join("config.json"))?;
    Ok(())
}

fn valid_artist(artist: &str) -> bool {
    artist.len() <= 20
        && artist.bytes().all(|b| b.is_ascii_digit())
        && artist.parse::<u64>().is_ok_and(|id| id > 0)
}

fn cache_file(app: &AppHandle, config: &AppConfig) -> Result<PathBuf> {
    let dir = app_data_dir(app)?;
    let configured_artist = config.netease_artist_id.trim();
    let artist = if configured_artist.is_empty() {
        "122546004"
    } else {
        configured_artist
    };
    anyhow::ensure!(valid_artist(artist), "网易云歌手 ID 无效");
    Ok(dir.join(format!("music_netease_{artist}.json")))
}

pub async fn load_music_data_for(app: &AppHandle, config: &AppConfig) -> Result<Vec<SongDetail>> {
    let path = cache_file(app, config)?;
    if !path.exists() {
        return Ok(Vec::new());
    }
    let data = fs::read_to_string(path).context("无法读取歌曲列表")?;
    from_str(&data).context("歌曲列表解析失败")
}

pub async fn load_music_data(app: &AppHandle) -> Result<Vec<SongDetail>> {
    let config = load_app_config(app).await?;
    load_music_data_for(app, &config).await
}

pub async fn save_music_data_for(
    app: &AppHandle,
    config: &AppConfig,
    songs: &[SongDetail],
) -> Result<()> {
    let path = cache_file(app, config)?;
    let dir = path.parent().context("歌曲目录无效")?;
    fs::create_dir_all(dir).context("无法创建应用目录")?;
    let temp = path.with_extension("json.tmp");
    fs::write(&temp, to_string_pretty(songs)?).context("无法写入歌曲列表临时文件")?;
    // std::fs::rename replaces an existing destination on Windows via MOVEFILE_REPLACE_EXISTING.
    fs::rename(&temp, &path).context("无法原子替换歌曲列表")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_read_without_writes_and_save_only_typed_preferences() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path();
        let path = dir.join("config.json");
        assert_eq!(read_config(dir).unwrap().audio_quality, "exhigh");
        assert!(!path.exists());
        let previous = r#"{"other":7,"app_config":{"audio_quality":"higher","cookie":"fixture","download_path":"Music"}}"#;
        fs::write(&path, previous).unwrap();
        let mut config = read_config(dir).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), previous);
        assert_eq!(config.audio_quality, "exhigh");
        assert_eq!(config.download_path, "Music");
        config.audio_quality = "lossless".into();
        write_config(dir, config).unwrap();
        assert_eq!(read_config(dir).unwrap().audio_quality, "lossless");
        assert_eq!(read_store(dir).unwrap()["other"], 7);
        assert!(!fs::read_to_string(&path).unwrap().contains("fixture"));
        fs::write(&path, "broken").unwrap();
        assert!(write_config(dir, AppConfig::default()).is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), "broken");
    }

    #[test]
    fn normalizes_artist_separator_without_adding_or_removing_spaces() {
        for separator in [";", "/", ",", "、", " & "] {
            let config = normalize_app_config(AppConfig {
                artist_separator: separator.into(),
                ..Default::default()
            });
            assert_eq!(config.artist_separator, separator);
            let saved = serde_json::to_value(&config).unwrap();
            assert_eq!(saved["artist_separator"], separator);
        }
        for separator in ["", " ", " ; ", "; ", " / ", "&", "\\", "\n", "unknown"] {
            let config = normalize_app_config(AppConfig {
                artist_separator: separator.into(),
                ..Default::default()
            });
            assert_eq!(config.artist_separator, ";", "invalid: {separator:?}");
        }
    }

    #[test]
    fn legacy_config_migrates_quality_and_defaults_artist_separator() {
        let legacy: AppConfig = from_value(serde_json::json!({
            "download_path": "Music", "audio_quality": "higher"
        }))
        .unwrap();
        let config = normalize_app_config(legacy);
        assert_eq!(config.artist_separator, ";");
        assert_eq!(config.audio_quality, "exhigh");
        assert_eq!(config.download_path, "Music");
    }
}
