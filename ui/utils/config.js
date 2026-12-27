import { invoke } from "@tauri-apps/api/core"

export const DEFAULT_CONFIG = {
  download_path: "",
  concurrent_downloads: 3,
  download_instrumental: false,
  download_lyrics: false,
  id3_date_format: "year",
  artist_separator: ";",
  custom_album: "none",
  show_cover: true,
  language: "zh-Hans",
  netease_artist_id: "122546004",
  audio_quality: "exhigh",
}

export const CONFIG_CHANGED_EVENT = "app-config-changed"

const CONFIG_KEYS = Object.keys(DEFAULT_CONFIG)
const AUDIO_QUALITIES = new Set(["standard", "higher", "exhigh", "lossless", "hires"])

function migrateConfig(config) {
  const migrated = { ...DEFAULT_CONFIG }
  if (config && typeof config === "object") {
    for (const key of CONFIG_KEYS) {
      if (key in config) migrated[key] = config[key]
    }
  }
  const artistId = String(migrated.netease_artist_id)
  migrated.netease_artist_id =
    /^\d{1,20}$/.test(artistId) && /[1-9]/.test(artistId) ? artistId : DEFAULT_CONFIG.netease_artist_id
  if (migrated.audio_quality === "higher") migrated.audio_quality = "exhigh"
  migrated.audio_quality = AUDIO_QUALITIES.has(migrated.audio_quality)
    ? migrated.audio_quality
    : DEFAULT_CONFIG.audio_quality
  if (![";", "/", ",", "、", " & "].includes(migrated.artist_separator)) migrated.artist_separator = ";"
  return migrated
}

export async function getConfig() {
  return migrateConfig(await invoke("get_app_config"))
}

export async function saveConfig(config) {
  const nextConfig = migrateConfig(config)
  await invoke("save_app_config", { config: nextConfig })
  window.dispatchEvent(new CustomEvent(CONFIG_CHANGED_EVENT, { detail: nextConfig }))
}

export async function resetConfig() {
  await saveConfig(DEFAULT_CONFIG)
}
