//! Lidarr's `RenameTrackFileService`: what renaming would make of each
//! file (`rename`), and the file name the naming settings give a track
//! file (`FileNameBuilder.BuildTrackFileName`).

use std::path::Path;

use rusqlite::{params, Connection};
use serde_json::{json, Value};

use super::decide::DecisionEnv;
use super::events::MusicImportEvent;
use crate::downloads::grab::file_flag_names;
use crate::mediafiles::transfer::{self, TransferMode};
use crate::music::decision::history_event;

use crate::music::naming::NamedTracks;
use crate::music::store::{self, Artist, TrackFile};

/// `BuildTrackFileName`: the original name when renaming is off, else the
/// track format's.
pub fn build_track_file_name(
    conn: &Connection,
    artist: &Artist,
    file: &TrackFile,
    tracks: crate::music::naming::NamedTracks<'_>,
    extension: &str,
) -> anyhow::Result<String> {
    let naming = store::naming(conn)?;
    if !naming.rename_tracks {
        return Ok(format!("{}{extension}", original_title(file)));
    }
    let max = crate::music::naming::MAX_FILE_PATH_LENGTH - artist.path.len() as i64 - 1;
    crate::music::naming::track_file_name(conn, &naming, artist, file, tracks, extension, max)
}

/// `GetOriginalTitle`: the scene name, else the file's own name.
pub fn original_title(file: &TrackFile) -> String {
    match file.scene_name.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(scene) => scene.to_string(),
        None => crate::mediafiles::file_stem(&file.path).to_string(),
    }
}

/// `RenameTrackFilePreview` as `RenameTrackResource` writes it.
#[derive(Debug, Clone, PartialEq)]
pub struct RenamePreview {
    pub artist_id: i64,
    pub album_id: i64,
    pub track_numbers: Vec<i64>,
    pub track_file_id: i64,
    pub existing_path: String,
    pub new_path: String,
}

impl RenamePreview {
    pub fn resource(&self) -> Value {
        json!({
            "artistId": self.artist_id,
            "albumId": self.album_id,
            "trackNumbers": self.track_numbers,
            "trackFileId": self.track_file_id,
            "existingPath": self.existing_path,
            "newPath": self.new_path,
        })
    }
}

/// A track file with the (absolute track number, album id) of each track it is the file of.
type FileWithTracks = (TrackFile, Vec<(i64, i64)>);

/// The files of an artist (or of one of its albums) with the tracks of
/// the monitored releases each is the file of, in the repository's order.
fn files_with_tracks(
    conn: &Connection,
    artist: &Artist,
    album_id: Option<i64>,
) -> anyhow::Result<Vec<FileWithTracks>> {
    let files = match album_id {
        Some(id) => store::track_files_where(conn, "WHERE f.album_id = ?1 ORDER BY f.id", [id])?,
        None => store::track_files_where(
            conn,
            "JOIN albums b ON b.id = f.album_id WHERE b.artist_metadata_id = ?1 ORDER BY f.id",
            [artist.metadata.id],
        )?,
    };
    let mut stmt = conn.prepare_cached(
        "SELECT t.absolute_track_number, r.album_id FROM tracks t JOIN album_releases r ON r.id = t.album_release_id
          WHERE t.track_file_id = ?1 AND r.monitored = 1 ORDER BY t.id",
    )?;
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let tracks = stmt
            .query_map([f.id], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<(i64, i64)>, _>>()?;
        out.push((f, tracks));
    }
    Ok(out)
}

/// `GetRenamePreviews(artistId[, albumId])`; `None` when the artist does
/// not exist.
pub fn previews(
    conn: &Connection,
    artist_id: i64,
    album_id: Option<i64>,
) -> anyhow::Result<Option<Vec<RenamePreview>>> {
    let Some(artist) = store::get_artist(conn, artist_id)? else {
        return Ok(None);
    };
    let mut out = Vec::new();
    for (file, tracks) in files_with_tracks(conn, &artist, album_id)? {
        let Some(&(_, album)) = tracks.first() else {
            tracing::warn!("File ({}) is not linked to any tracks", file.path);
            continue;
        };
        let extension = match crate::mediafiles::extension(&file.path) {
            "" => String::new(),
            e => format!(".{}", e.trim_start_matches('.')),
        };
        let name = build_track_file_name(conn, &artist, &file, NamedTracks::OfFile, &extension)?;
        let new_path = crate::mediafiles::join(&artist.path, &name);
        if file.path != new_path {
            out.push(RenamePreview {
                artist_id: artist.id,
                album_id: album,
                track_numbers: tracks.iter().map(|(n, _)| *n).collect(),
                track_file_id: file.id,
                existing_path: file.path.clone(),
                new_path,
            });
        }
    }
    // `OrderByDescending` is stable.
    let first = |p: &RenamePreview| p.track_numbers.first().copied().unwrap_or(0);
    if album_id.is_some() {
        out.sort_by_key(|p| std::cmp::Reverse(first(p)));
    } else {
        out.sort_by(|a, b| b.album_id.cmp(&a.album_id).then(first(b).cmp(&first(a))));
    }
    Ok(Some(out))
}

/// `Execute(RenameFilesCommand)`: the files of an artist moved where the
/// naming puts them, each rename in the history. Returns the events and
/// the command's messages.
pub fn rename_files(
    env: &DecisionEnv,
    artist_id: i64,
    file_ids: &[i64],
) -> (Vec<MusicImportEvent>, Vec<String>) {
    rename(env, artist_id, Some(file_ids))
}

/// `Execute(RenameArtistCommand)`: every file of each artist, as
/// Artist index > Select > Organize asks.
pub fn rename_artists(env: &DecisionEnv, artist_ids: &[i64]) -> (Vec<MusicImportEvent>, Vec<String>) {
    let mut events = Vec::new();
    let mut messages = Vec::new();
    for id in artist_ids {
        let (e, m) = rename(env, *id, None);
        events.extend(e);
        messages.extend(m);
    }
    (events, messages)
}

/// The files given (`RenameFilesCommand`), or all of the artist's
/// (`RenameArtistCommand`, `None`), with the command's messages.
fn rename(
    env: &DecisionEnv,
    artist_id: i64,
    file_ids: Option<&[i64]>,
) -> (Vec<MusicImportEvent>, Vec<String>) {
    let whole_artist = file_ids.is_none();
    let db = &env.db;
    let now = env.now;
    let ids = file_ids.map(<[i64]>::to_vec);
    let loaded = db.call_blocking(move |conn| {
        let Some(artist) = store::get_artist(conn, artist_id)? else {
            return Ok((None, Vec::new()));
        };
        let ids = match ids {
            Some(ids) => ids,
            // `GetFilesByArtist`: the files with a track on a monitored
            // release of the artist's albums. A file without one keeps
            // its place, as in the previews: named from its own title,
            // it would land at the artist's root.
            None => conn
                .prepare(
                    "SELECT DISTINCT f.id FROM track_files f JOIN albums b ON b.id = f.album_id
                       JOIN tracks t ON t.track_file_id = f.id
                       JOIN album_releases r ON r.id = t.album_release_id AND r.monitored = 1
                      WHERE b.artist_metadata_id = ?1 ORDER BY f.id",
                )?
                .query_map([artist.metadata.id], |r| r.get::<_, i64>(0))?
                .collect::<Result<_, _>>()?,
        };
        let mut files = Vec::new();
        for id in &ids {
            files.extend(store::get_track_file(conn, *id)?);
        }
        Ok((Some(artist), files))
    });
    let Ok((Some(artist), files)) = loaded else {
        return (Vec::new(), Vec::new());
    };
    let mut messages = vec![if whole_artist {
        format!("Renaming all files in artist: {}", artist.metadata.name)
    } else {
        format!("Renaming {} files for {}", files.len(), artist.metadata.name)
    }];
    let mut events = Vec::new();
    let mut renamed: Vec<(TrackFile, String)> = Vec::new();
    for mut file in files {
        let previous = file.path.clone();
        let extension = match crate::mediafiles::extension(&previous) {
            "" => String::new(),
            e => format!(".{}", e.trim_start_matches('.')),
        };
        let (a, f) = (artist.clone(), file.clone());
        let Ok(new_path) = db.call_blocking(move |conn| {
            super::approve::build_track_file_path(conn, &a, &f, NamedTracks::OfFile, &extension)
        }) else {
            continue;
        };
        if new_path == previous {
            tracing::debug!("File not renamed, source and destination are the same: {previous}");
            continue;
        }
        // `TrackFileMovingService`: `EnsureTrackFolder`, then the move,
        // each told to root folder watching first.
        if let Some(folder) = crate::mediafiles::parent_path(&new_path) {
            env.changes.report(&[artist.path.as_str(), folder]);
            if !Path::new(folder).is_dir() {
                if let Err(e) = transfer::create_folder(&env.config, Path::new(folder)) {
                    tracing::warn!(error = %e, "Unable to create folder {folder}");
                }
            }
        }
        env.changes.report(&[previous.as_str(), new_path.as_str()]);
        match transfer::transfer_file(Path::new(&previous), Path::new(&new_path), TransferMode::Move) {
            Ok(_) => {}
            Err(transfer::TransferError::DestinationExists(_)) => {
                tracing::warn!("File not renamed, there is already a file at the destination: {new_path}");
                continue;
            }
            Err(e) => {
                tracing::error!(error = %e, "Failed to rename file {previous}");
                continue;
            }
        }
        file.path = new_path;
        super::filedate::change_file_date(db, &env.config, &file.path, file.album_id);
        let (f, prev, artist_id) = (file.clone(), previous.clone(), artist.id);
        let written = db.call_blocking(move |conn| {
            let tx = conn.transaction()?;
            tx.execute("UPDATE track_files SET path = ?2 WHERE id = ?1", params![f.id, f.path])?;
            for track in super::approve::tracks_of_file(&tx, f.id)? {
                let id = crate::store::sequence::next_id(&tx, "history")?;
                tx.execute(
                    "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                    params![
                        id,
                        artist_id,
                        f.album_id,
                        track,
                        prev,
                        crate::time::format_utc_precise(now),
                        f.quality.to_string(),
                        json!({
                            "sourcePath": prev,
                            "path": f.path,
                            "releaseGroup": f.release_group,
                            "size": f.size.to_string(),
                            "indexerFlags": file_flag_names(f.indexer_flags),
                        })
                        .to_string(),
                        history_event::TRACK_FILE_RENAMED,
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        });
        if let Err(e) = written {
            // The row still names the old path: put the file back there.
            tracing::error!(error = %e, "Failed to record the rename of {previous}");
            if let Err(e) =
                transfer::transfer_file(Path::new(&file.path), Path::new(&previous), TransferMode::Move)
            {
                tracing::error!(error = %e, "Failed to move {} back to {previous}", file.path);
            }
            continue;
        }
        events.push(MusicImportEvent::TrackFileRenamed {
            file: Box::new(file.clone()),
            artist_id: artist.id,
            previous_path: previous.clone(),
        });
        renamed.push((file, previous));
    }
    if !renamed.is_empty() {
        transfer::remove_empty_subfolders(Path::new(&artist.path));
        events.push(MusicImportEvent::ArtistRenamed {
            artist_id: artist.id,
            renamed: renamed.clone(),
        });
    }
    messages.push(format!(
        "{} {}track files renamed for {}",
        renamed.len(),
        if whole_artist { "" } else { "selected " },
        artist.metadata.name
    ));
    (events, messages)
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::db::Db;
    use crate::music::fingerprint::AllowFingerprinting;
    use crate::store::config::MediaManagementConfig;
    use crate::Personality;

    /// `RenameArtistCommand` moves the files with a track of the monitored
    /// release; a file without one stays where it is, as in the previews.
    #[test]
    fn renaming_an_artist_leaves_a_file_without_tracks_in_place() {
        let root = std::env::temp_dir().join(format!("unarr-music-rename-artist-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let artist = root.join("Artist");
        std::fs::create_dir_all(artist.join("Album")).unwrap();
        let (tracked, trackless) = (artist.join("Album/one.mp3"), artist.join("Album/two.mp3"));
        std::fs::write(&tracked, b"one").unwrap();
        std::fs::write(&trackless, b"two").unwrap();
        let db = Db::open_in_memory_for(Personality::Lidarr).unwrap();
        let artist_path = artist.to_string_lossy().into_owned();
        let paths = [
            tracked.to_string_lossy().into_owned(),
            trackless.to_string_lossy().into_owned(),
        ];
        db.call_blocking(move |conn| {
            conn.execute_batch(
                "INSERT INTO artist_metadata (id, foreign_artist_id, name) VALUES (1, 'a', 'Artist');
                 INSERT INTO albums (id, foreign_album_id, artist_metadata_id, title, clean_title, album_type)
                   VALUES (1, 'b', 1, 'Album', 'album', 'Album');
                 INSERT INTO album_releases (id, foreign_release_id, album_id, title, status, media, track_count, monitored)
                   VALUES (1, 'r', 1, 'Album', 'Official', '[{\"number\": 1, \"name\": \"\", \"format\": \"CD\"}]', 1, 1);
                 INSERT INTO tracks (id, foreign_track_id, foreign_recording_id, album_release_id, artist_metadata_id,
                                     title, track_file_id, medium_number, absolute_track_number)
                   VALUES (1, 't', 't', 1, 1, 'Track', 1, 1, 1);",
            )?;
            conn.execute(
                "INSERT INTO artists (id, artist_metadata_id, clean_name, path) VALUES (1, 1, 'artist', ?1)",
                [&artist_path],
            )?;
            for (id, path) in paths.iter().enumerate() {
                conn.execute(
                    "INSERT INTO track_files (id, album_id, path, size, quality, date_added, modified)
                     VALUES (?1, 1, ?2, 3, '{\"quality\": 3, \"revision\": {\"version\": 1, \"real\": 0, \"isRepack\": false}}',
                             '2020-01-01T00:00:00Z', '2020-01-01T00:00:00Z')",
                    params![id as i64 + 1, path],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let env = DecisionEnv {
            db: db.clone(),
            acoustid: None,
            fpcalc: None,
            allow_fingerprinting: AllowFingerprinting::Never,
            metadata: None,
            config: MediaManagementConfig::default(),
            tags: Default::default(),
            now: chrono::Utc::now(),
            changes: Default::default(),
        };

        rename_artists(&env, &[1]);

        let rows: Vec<String> = db
            .call_blocking(|conn| {
                Ok(conn
                    .prepare("SELECT path FROM track_files ORDER BY id")?
                    .query_map([], |r| r.get(0))?
                    .collect::<Result<_, _>>()?)
            })
            .unwrap();
        let moved = PathBuf::from(&rows[0]);
        assert_ne!(moved, tracked, "the file with a track is renamed");
        assert!(moved.is_file() && !tracked.exists());
        assert_eq!(
            PathBuf::from(&rows[1]),
            trackless,
            "the file without tracks keeps its row"
        );
        assert!(trackless.is_file(), "and its place");
        let _ = std::fs::remove_dir_all(&root);
    }
}
