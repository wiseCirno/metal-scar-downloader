use crate::api::fetch_all_songs;
use crate::config::{load_app_config, load_music_data_for, save_music_data_for};
use crate::models::SongDetail;
use anyhow::{Result, anyhow};
use std::collections::HashMap;

fn restore_local_metadata(songs: &mut [SongDetail], old: &HashMap<String, SongDetail>) {
    // A track may have its own release date. Only reuse an album date if
    // cached tracks agree, and never overwrite a fresh upstream date.
    let mut dates = HashMap::new();
    for song in old.values() {
        if song.album_id.is_empty()
            || chrono::NaiveDate::parse_from_str(&song.publish, "%Y-%m-%d").is_err()
        {
            continue;
        }
        let date = Some(song.publish.as_str());
        let cached = dates.entry(song.album_id.as_str()).or_insert(date);
        if *cached != date {
            *cached = None;
        }
    }
    for song in songs {
        if let Some(previous) = old.get(&song.id) {
            song.download = previous.download;
            song.downloaded_quality
                .clone_from(&previous.downloaded_quality);
        }
        if song.publish.is_empty()
            && let Some(Some(date)) = dates.get(song.album_id.as_str())
        {
            song.publish = (*date).to_owned();
        }
    }
}

pub async fn refresh_music_data(app: &tauri::AppHandle) -> Result<Vec<SongDetail>> {
    let config = load_app_config(app).await?;
    let old: HashMap<String, SongDetail> = load_music_data_for(app, &config)
        .await?
        .into_iter()
        .map(|song| (song.id.clone(), song))
        .collect();

    // Fetch fully before writing so upstream errors never replace a good local cache.
    let catalog = crate::netease::Catalog::open(app).await?;
    let mut songs = fetch_all_songs(&catalog, &config.netease_artist_id).await?;
    restore_local_metadata(&mut songs, &old);
    let mut album_dates = HashMap::new();
    for song in songs.iter().filter(|song| song.publish.is_empty()) {
        if album_dates.contains_key(&song.album_id) {
            continue;
        }
        let date = catalog.album_date(&song.album_id).await?;
        album_dates.insert(song.album_id.clone(), date);
    }
    for song in &mut songs {
        if song.publish.is_empty()
            && let Some(Some(date)) = album_dates.get(&song.album_id)
        {
            song.publish.clone_from(date);
        }
    }
    songs.sort_by(|a, b| {
        b.publish
            .cmp(&a.publish)
            .then(a.album_title.cmp(&b.album_title))
            .then(a.disc.cmp(&b.disc))
            .then(a.track.cmp(&b.track))
            .then(a.id.cmp(&b.id))
    });
    save_music_data_for(app, &config, &songs)
        .await
        .map_err(|_| anyhow!("NETEASE_CATALOG_SAVE"))?;
    Ok(songs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downloaded_state_is_keyed_by_netease_song_id() {
        let mut fresh = vec![
            SongDetail {
                id: "100".into(),
                download: false,
                ..Default::default()
            },
            SongDetail {
                id: "200".into(),
                download: false,
                ..Default::default()
            },
        ];
        let old = HashMap::from([(
            "100".to_string(),
            SongDetail {
                id: "100".into(),
                download: true,
                downloaded_quality: "hires".into(),
                ..Default::default()
            },
        )]);
        restore_local_metadata(&mut fresh, &old);
        assert!(fresh[0].download);
        assert_eq!(fresh[0].downloaded_quality, "hires");
        assert!(!fresh[1].download);
    }

    #[test]
    fn reuse_dates_only_for_matching_unambiguous_albums() {
        let song = |album: &str, date: &str| SongDetail {
            album_id: album.into(),
            publish: date.into(),
            ..Default::default()
        };
        let old = HashMap::from([
            ("1".into(), song("11", "2026-10-10")),
            ("2".into(), song("22", "2026-11-12")),
            ("3".into(), song("22", "2026-11-13")),
            ("4".into(), song("33", "broken")),
        ]);
        let mut songs = vec![
            song("11", ""),
            song("11", "2026-12-01"),
            song("22", ""),
            song("33", ""),
            song("44", ""),
        ];
        restore_local_metadata(&mut songs, &old);
        assert_eq!(songs[0].publish, "2026-10-10");
        assert_eq!(songs[1].publish, "2026-12-01");
        assert!(songs[2..].iter().all(|s| s.publish.is_empty()));
    }
}
