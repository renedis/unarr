//! `RenameEpisodeFileService`: what a series' files would be called under
//! the naming settings, and the renames themselves.

use chrono::{DateTime, Utc};
use rusqlite::Connection;

use super::approve::{self, Failure};
use super::decide::Environment;
use super::events::{self, EpisodeFileRenamed, Events, ImportEvent};
use super::transfer;
use crate::db::Db;
use crate::model::{Episode, EpisodeFile, Series};
use crate::store;

/// `RenameEpisodeFilePreview`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenamePreview {
    pub series_id: i64,
    pub season_number: i64,
    pub episode_numbers: Vec<i64>,
    pub episode_file_id: i64,
    pub existing_path: String,
    pub new_path: String,
}

/// `GetPreviews(series, episodes, files)`: the files whose path would
/// change.
pub fn previews(
    env: &Environment,
    series: &Series,
    episodes: &[Episode],
    files: &[EpisodeFile],
) -> Vec<RenamePreview> {
    let mut out = Vec::new();
    for file in files {
        let in_file: Vec<Episode> = episodes
            .iter()
            .filter(|e| e.episode_file_id == file.id)
            .cloned()
            .collect();
        let current = super::join(&series.path, &file.relative_path);
        if in_file.is_empty() {
            tracing::warn!("File ({current}) is not linked to any episodes");
            continue;
        }
        let formats = crate::decision::formats::file_formats(&env.catalog, file, series);
        let Ok(new_path) = approve::build_file_path(
            env,
            series,
            &in_file,
            file,
            &current,
            super::extension(&current),
            &formats,
            false,
        ) else {
            continue;
        };
        // `PathEquals(..., StringComparison.Ordinal)`: case matters here.
        if current.trim_end_matches('/') != new_path.trim_end_matches('/') {
            out.push(RenamePreview {
                series_id: series.id,
                season_number: in_file[0].season_number,
                episode_numbers: in_file.iter().map(|e| e.episode_number).collect(),
                episode_file_id: file.id,
                existing_path: file.relative_path.clone(),
                new_path: super::relative_path(&series.path, &new_path).to_string(),
            });
        }
    }
    out
}

/// `FileNameBuilder.UpdateMediaInfoIfNeeded`: the media info of a file read
/// again when its name has a token that the stored one is too old for. The
/// probe runs here, not on the database's thread.
fn refresh_media_info(
    db: &Db,
    env: &Environment,
    series: &Series,
    episodes: &[Episode],
    file: &mut EpisodeFile,
) -> anyhow::Result<()> {
    let Some(first) = episodes
        .iter()
        .min_by_key(|e| (e.season_number, e.episode_number))
    else {
        return Ok(());
    };
    let needed = crate::naming::needed_media_info_revision(
        series.series_type,
        first.season_number,
        episodes.iter().all(|e| e.absolute_episode_number.is_some()),
        &env.naming,
    );
    let revision = file
        .media_info
        .as_ref()
        .and_then(|info| info.get("schemaRevision")?.as_i64())
        .unwrap_or(0);
    if needed.is_none_or(|n| revision >= n) {
        return Ok(());
    }
    if !env.config.enable_media_info {
        tracing::debug!("MediaInfo is disabled");
        return Ok(());
    }
    let path = super::join(&series.path, &file.relative_path);
    if !std::path::Path::new(&path).is_file() {
        tracing::debug!("Can't update MediaInfo because '{path}' does not exist");
        return Ok(());
    }
    if let Some(info) = super::mediainfo::probe(std::path::Path::new(&path)) {
        file.media_info = Some(info.model);
        let stored = file.clone();
        db.call_blocking(move |conn| store::episodes::update_file(conn, &stored))?;
        tracing::debug!("Updated MediaInfo for '{path}'");
    }
    Ok(())
}

/// `refresh_media_info` for the files a preview of a series, or of one of
/// its seasons, is about to name. File work: call it off the async runtime.
pub fn refresh_media_info_for_previews(
    db: &Db,
    env: &Environment,
    series: &Series,
    season: Option<i64>,
) -> anyhow::Result<()> {
    let series_id = series.id;
    let (episodes, files) = db.call_blocking(move |conn| {
        Ok((
            store::episodes::list_episodes(conn, series_id, season)?,
            match season {
                Some(s) => store::episodes::list_files_by_season(conn, series_id, s)?,
                None => store::episodes::list_files(conn, series_id)?,
            },
        ))
    })?;
    for mut file in files {
        let in_file: Vec<Episode> = episodes
            .iter()
            .filter(|e| e.episode_file_id == file.id)
            .cloned()
            .collect();
        refresh_media_info(db, env, series, &in_file, &mut file)?;
    }
    Ok(())
}

/// `GetRenamePreviews(seriesId)`: newest season and episode first.
pub fn previews_for_series(
    conn: &Connection,
    env: &Environment,
    series: &Series,
) -> anyhow::Result<Vec<RenamePreview>> {
    let episodes = store::episodes::list_episodes(conn, series.id, None)?;
    let files = store::episodes::list_files(conn, series.id)?;
    let mut out = previews(env, series, &episodes, &files);
    out.sort_by(|a, b| {
        b.season_number
            .cmp(&a.season_number)
            .then(b.episode_numbers.first().cmp(&a.episode_numbers.first()))
    });
    Ok(out)
}

/// `GetRenamePreviews(seriesId, seasonNumber)`.
pub fn previews_for_season(
    conn: &Connection,
    env: &Environment,
    series: &Series,
    season: i64,
) -> anyhow::Result<Vec<RenamePreview>> {
    let episodes = store::episodes::list_episodes(conn, series.id, Some(season))?;
    let files = store::episodes::list_files_by_season(conn, series.id, season)?;
    let mut out = previews(env, series, &episodes, &files);
    out.sort_by(|a, b| b.episode_numbers.first().cmp(&a.episode_numbers.first()));
    Ok(out)
}

/// `RenameFiles(episodeFiles, series)`: each file moved, its row written,
/// the history told; the series' empty folders pruned at the end.
pub fn rename_files(
    db: &Db,
    env: &Environment,
    series: &Series,
    files: Vec<EpisodeFile>,
    now: DateTime<Utc>,
) -> anyhow::Result<(Vec<EpisodeFileRenamed>, Events)> {
    let mut events = Events::default();
    let mut renamed = Vec::new();
    let root_folders = db.call_blocking(|conn| store::catalog::list_root_folders(conn))?;
    for mut file in files {
        let previous_path = super::join(&series.path, &file.relative_path);
        let file_id = file.id;
        let episodes = db.call_blocking(move |conn| store::episodes::list_episodes_by_file(conn, file_id))?;
        tracing::debug!("Renaming episode file: {}", previous_path);
        if let Err(e) = refresh_media_info(db, env, series, &episodes, &mut file) {
            tracing::error!("Failed to rename file {previous_path}: {e:#}");
            continue;
        }
        match approve::move_episode_file(env, &root_folders, series, &episodes, &mut file) {
            Ok(()) => {
                let ev = EpisodeFileRenamed {
                    series: series.clone(),
                    file: file.clone(),
                    episodes,
                    original_path: previous_path.clone(),
                };
                let (file2, ev2) = (file.clone(), ev.clone());
                db.call_blocking(move |conn| {
                    store::episodes::update_file(conn, &file2)?;
                    events::record_renamed(conn, &ev2, now)
                })?;
                tracing::debug!(
                    "Renamed episode file: {}",
                    super::join(&series.path, &file.relative_path)
                );
                renamed.push(ev.clone());
                events.push(ImportEvent::EpisodeFileRenamed(Box::new(ev)));
            }
            Err(Failure::DestinationExists(p)) => {
                tracing::warn!("File not renamed, there is already a file at the destination: {p}");
            }
            Err(Failure::SameFile(p)) => {
                tracing::debug!("File not renamed, source and destination are the same: {p}");
            }
            Err(e) => {
                tracing::error!("Failed to rename file {previous_path}: {}", e.detail());
            }
        }
    }
    if !renamed.is_empty() {
        // `ExtraService.Handle(SeriesRenamedEvent)`: the subtitles and other
        // extras of the series' files follow them to their names.
        let series_id = series.id;
        let all = db.call_blocking(move |conn| store::episodes::list_files(conn, series_id))?;
        if let Err(e) = super::extras::move_after_rename(db, series, &all, now) {
            tracing::warn!(error = %e, "Unable to move the extra files of {}", series.title);
        }
        transfer::remove_empty_subfolders(std::path::Path::new(&series.path));
        events.push(ImportEvent::SeriesRenamed {
            series_id: series.id,
            renamed: renamed.clone(),
        });
    }
    Ok((renamed, events))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::decision::testing;
    use crate::model::{QualityModel, ReleaseType, SeriesType};
    use crate::naming::needed_media_info_revision;

    #[test]
    fn the_dynamic_range_tokens_ask_for_newer_media_info() {
        let mut naming = crate::model::NamingConfig {
            rename_episodes: true,
            ..Default::default()
        };
        let mut needed = |standard: &str, daily: &str, series_type, season| {
            naming.standard_episode_format = standard.into();
            naming.daily_episode_format = daily.into();
            needed_media_info_revision(series_type, season, false, &naming)
        };
        let (plain, range, kind) = (
            "{Series Title} {MediaInfo VideoCodec}",
            "{Series Title}/{[MediaInfo VideoDynamicRange]}",
            "{Series Title} {MediaInfo VideoDynamicRange} {-mediainfo.videodynamicrangetype}",
        );
        assert_eq!(needed(plain, kind, SeriesType::Standard, 1), None);
        assert_eq!(needed(range, plain, SeriesType::Standard, 1), Some(5));
        assert_eq!(needed(plain, kind, SeriesType::Daily, 1), Some(11));
        // The specials of a daily series take the standard format.
        assert_eq!(needed(plain, kind, SeriesType::Daily, 0), None);
        naming.standard_episode_format = kind.into();
        naming.rename_episodes = false;
        assert_eq!(
            needed_media_info_revision(SeriesType::Standard, 1, false, &naming),
            None
        );
    }

    /// Media info of revision 9 has no type of dynamic range: a name with
    /// it reads the file again, in a preview and in a rename; another name
    /// leaves it as it is.
    #[test]
    fn old_media_info_is_read_again_for_the_name_that_needs_it() {
        if !crate::mediafiles::mediainfo::ffprobe_available() {
            eprintln!("ffprobe not available, skipping");
            return;
        }
        let root = std::env::temp_dir().join(format!("unarr_rename_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let mut series = testing::series(1, "The Show", 1);
        series.path = root.join("The Show").to_string_lossy().into_owned();
        std::fs::create_dir_all(&series.path).unwrap();
        let clip =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/media/episode.mkv");
        std::fs::copy(&clip, std::path::Path::new(&series.path).join("old.mkv")).unwrap();
        let db = Db::open_in_memory().unwrap();
        let (series2, tv) = (series.clone(), root.to_string_lossy().into_owned());
        let mut env = db
            .call_blocking(move |conn| {
                store::catalog::insert_quality_profile(conn, &testing::default_profile(&[], 7, true))?;
                store::catalog::insert_root_folder(conn, &crate::model::RootFolder { id: 1, path: tv })?;
                store::series::insert(conn, &series2)?;
                store::episodes::insert_file(
                    conn,
                    &EpisodeFile {
                        id: 1,
                        series_id: 1,
                        season_number: 1,
                        relative_path: "old.mkv".into(),
                        original_file_path: None,
                        size: 1,
                        date_added: Utc::now(),
                        scene_name: None,
                        release_group: None,
                        release_hash: None,
                        quality: QualityModel {
                            quality_id: 7,
                            version: 1,
                            real: 0,
                            is_repack: false,
                        },
                        languages: vec![1],
                        media_info: Some(serde_json::json!({"schemaRevision": 9, "videoFormat": "stale"})),
                        indexer_flags: 0,
                        release_type: ReleaseType::SingleEpisode,
                    },
                )?;
                let mut episode = testing::episode(1, 1, 1, 1);
                episode.episode_file_id = 1;
                store::episodes::insert_episode(conn, &episode)?;
                Environment::load(conn, Utc::now())
            })
            .unwrap();
        env.naming.rename_episodes = true;
        let format = || {
            let file = db
                .call_blocking(|conn| store::episodes::get_file(conn, 1))
                .unwrap()
                .unwrap();
            file.media_info.unwrap()["videoFormat"]
                .as_str()
                .unwrap()
                .to_string()
        };
        env.naming.standard_episode_format = "{Series Title} {MediaInfo VideoDynamicRange}".into();
        refresh_media_info_for_previews(&db, &env, &series, None).unwrap();
        assert_eq!(format(), "stale");

        env.naming.standard_episode_format =
            "{Series Title} S{season:00}E{episode:00} {MediaInfo VideoDynamicRangeType}".into();
        env.config.enable_media_info = false;
        refresh_media_info_for_previews(&db, &env, &series, None).unwrap();
        assert_eq!(format(), "stale", "switched off");
        env.config.enable_media_info = true;
        refresh_media_info_for_previews(&db, &env, &series, Some(2)).unwrap();
        assert_eq!(format(), "stale", "another season");
        refresh_media_info_for_previews(&db, &env, &series, Some(1)).unwrap();
        assert_eq!(format(), "h264");

        // The rename does it as well.
        let mut file = db
            .call_blocking(|conn| store::episodes::get_file(conn, 1))
            .unwrap()
            .unwrap();
        file.media_info = Some(serde_json::json!({"schemaRevision": 9, "videoFormat": "stale"}));
        let (renamed, _) = rename_files(&db, &env, &series, vec![file], Utc::now()).unwrap();
        assert_eq!(renamed.len(), 1);
        assert_eq!(format(), "h264");
        let _ = std::fs::remove_dir_all(&root);
    }
}
