//! Lidarr's `DiskScanService` (`RescanFolders`): the files of the root
//! folders (or of the folders asked for) read; the rows of files gone
//! from the disk dropped (`MediaFileTableCleanupService`); the new or
//! changed files identified and imported where they are, the ones that
//! match nothing kept as unmapped files.

use std::path::Path;

use super::approve::{self, delete_track_file, insert_track_file};
use super::decide::{self, DecisionConfig, DecisionEnv, DecisionOverrides, FilterFiles};
use super::events::{DeleteReason, MusicImportEvent};
use crate::music::store::{self, TrackFile};

/// What `RescanFoldersCommand` asks.
#[derive(Debug, Clone, Default)]
pub struct ScanOptions {
    pub folders: Option<Vec<String>>,
    pub filter: FilterFiles,
    pub add_new_artists: bool,
    pub artist_ids: Vec<i64>,
}

/// `FilterFilesType` by its JSON name.
pub fn parse_filter(name: &str) -> FilterFiles {
    match name.to_ascii_lowercase().as_str() {
        "none" => FilterFiles::None,
        "matched" => FilterFiles::Matched,
        _ => FilterFiles::Known,
    }
}

/// A path as `path_equals` compares it, for sets and maps.
fn path_key(path: &str) -> String {
    let path = path.trim_end_matches('/');
    if cfg!(windows) {
        path.to_ascii_lowercase()
    } else {
        path.to_string()
    }
}

/// `MediaFileService.GetFilesWithBasePath`.
fn files_with_base_path(env: &DecisionEnv, folder: &str) -> Vec<TrackFile> {
    let like = format!("{}/%", folder.trim_end_matches('/'));
    env.db
        .call_blocking(move |conn| {
            store::track_files_where(conn, "WHERE f.path LIKE ?1 ORDER BY f.id", [like])
        })
        .unwrap_or_default()
}

/// The library's artist id of an album, 0 for none.
fn artist_of_album(env: &DecisionEnv, album_id: i64) -> i64 {
    env.db
        .call_blocking(move |conn| Ok(store::get_album(conn, album_id)?.map_or(0, |a| a.artist_id)))
        .unwrap_or(0)
}

/// `MediaFileTableCleanupService.Clean`: the rows of the folder's files
/// that are not on the disk dropped. Their tracks are unlinked first, so
/// no history is written for them, as the recording shows. Returns
/// whether a track lost its file.
fn clean(env: &DecisionEnv, folder: &str, on_disk: &[String], events: &mut Vec<MusicImportEvent>) -> bool {
    let mut unlinked = false;
    let on_disk: std::collections::HashSet<String> = on_disk.iter().map(|p| path_key(p)).collect();
    let missing: Vec<TrackFile> = files_with_base_path(env, folder)
        .into_iter()
        .filter(|f| !on_disk.contains(&path_key(&f.path)))
        .collect();
    tracing::debug!(
        "The following files no longer exist on disk, removing from db:\n{}",
        missing
            .iter()
            .map(|f| f.path.as_str())
            .collect::<Vec<_>>()
            .join("\n")
    );
    for f in missing {
        let artist_id = artist_of_album(env, f.album_id);
        let (file, now) = (f.clone(), env.now);
        let deleted = env.db.call_blocking(move |conn| {
            let tracks = conn.execute(
                "UPDATE tracks SET track_file_id = 0 WHERE track_file_id = ?1",
                [file.id],
            )?;
            delete_track_file(conn, &file, artist_id, DeleteReason::MissingFromDisk, now)?;
            Ok(tracks > 0)
        });
        unlinked |= deleted.as_ref().is_ok_and(|t| *t);
        if deleted.is_ok() && f.album_id > 0 {
            events.push(MusicImportEvent::TrackFileDeleted {
                track_ids: Vec::new(),
                file: Box::new(f),
                artist_id,
                reason: DeleteReason::MissingFromDisk,
            });
        }
    }
    unlinked
}

/// `Scan(folders, filter, addNewArtists, artistIds)`. Returns the events
/// and the command's last message.
pub fn scan(env: &DecisionEnv, options: &ScanOptions) -> (Vec<MusicImportEvent>, String) {
    let mut events = Vec::new();
    let folders: Vec<String> = match &options.folders {
        Some(f) => f.clone(),
        None => env
            .db
            .call_blocking(|conn| {
                let mut stmt = conn.prepare("SELECT path FROM root_folders ORDER BY id")?;
                let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
                Ok(rows.collect::<Result<Vec<_>, _>>()?)
            })
            .unwrap_or_default(),
    };
    let mut message = String::new();
    let mut media_files: Vec<String> = Vec::new();
    let mut unlinked = false;
    for folder in &folders {
        let root = {
            let folder = folder.clone();
            env.db
                .call_blocking(move |conn| approve::best_root_folder(conn, &folder))
                .ok()
                .flatten()
        };
        let Some(root) = root else {
            tracing::error!("Not scanning {folder}, it's not a subdirectory of a defined root folder");
            return (events, message);
        };
        let exists = Path::new(folder).is_dir();
        if !exists {
            if !Path::new(&root).is_dir() {
                tracing::warn!("Artists' root folder ({root}) doesn't exist.");
                return (events, message);
            }
            if crate::mediafiles::transfer::folder_empty(Path::new(&root)) {
                tracing::warn!("Artists' root folder ({root}) is empty.");
                return (events, message);
            }
            tracing::debug!("Specified scan folder ({folder}) doesn't exist.");
            unlinked |= clean(env, folder, &[], &mut events);
            continue;
        }
        message = format!("Scanning {folder}");
        let files = decide::filter_files(folder, decide::audio_files(Path::new(folder), true));
        if files.is_empty() {
            tracing::warn!("Scan folder {folder} is empty.");
            continue;
        }
        unlinked |= clean(env, folder, &files, &mut events);
        media_files.extend(files);
    }
    // Not in Lidarr: once a track lost its file, the files of the library
    // with no track are read again too, so that a copy left of the file
    // gone takes the track (`docs/phase-6-lidarr.md`, "A copy of a mapped
    // file"). The `known` filter would skip it, unchanged.
    let filter = if unlinked && options.filter == FilterFiles::Known {
        FilterFiles::Matched
    } else {
        options.filter
    };
    let config = DecisionConfig {
        filter,
        include_existing: true,
        add_new_artists: options.add_new_artists,
        server_filter: Some(options.filter),
        ..Default::default()
    };
    let decisions = decide::import_decisions(
        env,
        media_files,
        &DecisionOverrides::default(),
        None,
        None,
        &config,
    );
    let (results, ev) = approve::import(
        env,
        decisions.clone(),
        false,
        None,
        crate::mediafiles::local::ImportMode::Auto,
    );
    events.extend(ev);
    // Counted once the missing artists and albums are added.
    let approved = results.iter().filter(|r| r.decision.approved()).count();
    message = format!("Importing {approved} tracks");
    // New files no album took are kept unmapped; known files that changed
    // are updated.
    let mut known: std::collections::HashMap<String, TrackFile> = std::collections::HashMap::new();
    for folder in &folders {
        for f in files_with_base_path(env, folder) {
            known.entry(path_key(&f.path)).or_insert(f);
        }
    }
    let now = env.now;
    let mut new_files = Vec::new();
    let mut updated = Vec::new();
    for d in &decisions {
        let Some(item) = &d.item else { continue };
        match known.get(&path_key(item.path())) {
            None => new_files.push(TrackFile {
                id: 0,
                album_id: 0,
                path: item.path().to_string(),
                size: item.local.size,
                quality: approve::quality_json(&item.quality),
                scene_name: None,
                release_group: None,
                media_info: approve::media_info_json(&item.local.file_track_info.media_info),
                date_added: crate::time::format_utc_precise(now),
                modified: crate::time::format_utc_precise(item.modified.unwrap_or(now)),
                original_file_path: None,
                indexer_flags: 0,
            }),
            Some(f) => {
                let stored = crate::music::decision::parse_date(&f.modified);
                let moved = match (item.modified, stored) {
                    (Some(a), Some(b)) => (a - b).num_milliseconds().abs() > 1000,
                    _ => false,
                };
                if f.size != item.local.size || moved {
                    let mut f = f.clone();
                    f.size = item.local.size;
                    f.modified = crate::time::format_utc_precise(item.modified.unwrap_or(now));
                    f.media_info = approve::media_info_json(&item.local.file_track_info.media_info);
                    f.quality = approve::quality_json(&item.quality);
                    updated.push(f);
                }
            }
        }
    }
    let count = new_files.len();
    let _ = env.db.call_blocking(move |conn| {
        let tx = conn.transaction()?;
        for mut f in new_files {
            insert_track_file(&tx, &mut f)?;
        }
        for f in updated {
            tx.execute(
                "UPDATE track_files SET size = ?2, modified = ?3, media_info = ?4, quality = ?5 WHERE id = ?1",
                rusqlite::params![f.id, f.size, f.modified, f.media_info.to_string(), f.quality.to_string()],
            )?;
        }
        tx.commit()?;
        Ok(())
    });
    tracing::debug!("Inserted {count} new unmatched trackfiles");
    for artist_id in &options.artist_ids {
        events.push(MusicImportEvent::ArtistScanned {
            artist_id: *artist_id,
        });
    }
    (events, message)
}
