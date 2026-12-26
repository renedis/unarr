//! `ImportApprovedTracks.EnsureArtistAdded` and `EnsureAlbumAdded`: the
//! artist and the album of files a scan matched to a release of the
//! metadata server (`AddNewArtists`) added to the library, with the
//! defaults of the root folder the files are in, before the files are
//! imported. The server is waited for here, on the scan's blocking
//! worker, never on the database's thread.

use std::sync::Arc;

use anyhow::{anyhow, bail, Context};
use rusqlite::{Connection, OptionalExtension};
use serde_json::json;

use super::approve::best_root_folder;
use super::decide::DecisionEnv;
use super::events::MusicImportEvent;
use super::library::DbLibrary;
use super::local::{TrackDecision, TrackRejection};
use crate::music::identification::candidates::Library;
use crate::music::identification::model::ReleaseInfo;
use crate::music::manage::{self, NewArtist};
use crate::music::metadata::LidarrMetadata;
use crate::music::refresh::{self, LibraryEvent, RefreshEnv};
use crate::music::remote::RemoteAlbum;
use crate::music::store::{self, Artist};

/// The metadata server, waited for from a blocking worker.
struct Server<'a> {
    metadata: &'a LidarrMetadata,
    handle: tokio::runtime::Handle,
}

/// Every approved file whose release is the server's (id 0) given the
/// library's artist, release and track, added if need be. An artist or an
/// album that cannot be added rejects the files of that album alone.
pub(super) fn add_missing(
    env: &DecisionEnv,
    decisions: &mut [TrackDecision],
    events: &mut Vec<MusicImportEvent>,
) {
    let mut albums: Vec<(Arc<ReleaseInfo>, Vec<usize>)> = Vec::new();
    for (i, d) in decisions.iter().enumerate().filter(|(_, d)| d.approved()) {
        let Some(release) = d.item.as_ref().and_then(|t| t.release()).filter(|r| r.id == 0) else {
            continue;
        };
        let album = &release.album.foreign_album_id;
        match albums
            .iter_mut()
            .find(|(r, _)| r.album.foreign_album_id == *album)
        {
            Some((_, files)) => files.push(i),
            None => albums.push((release.clone(), vec![i])),
        }
    }
    // No server, no release of the server: a download or a manual import.
    let (Some(metadata), Ok(handle)) = (&env.metadata, tokio::runtime::Handle::try_current()) else {
        return;
    };
    let server = Server { metadata, handle };
    for (release, files) in albums {
        let path = decisions[files[0]]
            .item
            .as_ref()
            .map_or("", |t| t.path())
            .to_string();
        let added = ensure_artist(env, &server, &release, &path, events)
            .map_err(|e| ("artist", e))
            .and_then(|artist| {
                ensure_album(env, &server, &release, &artist, events)
                    .map(|r| (artist, r))
                    .map_err(|e| ("album", e))
            });
        match added {
            Ok((artist, release)) => {
                for i in files {
                    let Some(item) = &mut decisions[i].item else {
                        continue;
                    };
                    let wanted = item.local.track.take().map(|t| t.foreign_track_id);
                    item.local.track = release
                        .tracks
                        .iter()
                        .find(|t| Some(&t.foreign_track_id) == wanted.as_ref())
                        .cloned();
                    item.artist = Some(artist.clone());
                    item.local.release = Some(release.clone());
                    if item.local.track.is_none() {
                        reject(&mut decisions[i], "album");
                    }
                }
            }
            Err((what, e)) => {
                tracing::error!(
                    "Failed to add {what} {} - {} [{}]: {e:#}",
                    release.album.artist.name,
                    release.album.title,
                    release.album.foreign_album_id
                );
                for i in files {
                    reject(&mut decisions[i], what);
                }
            }
        }
    }
}

fn reject(decision: &mut TrackDecision, what: &str) {
    decision.rejections.push(TrackRejection {
        reason: format!("Failed to add missing {what}"),
        temporary: true,
    });
}

fn artist_by_foreign_id(conn: &Connection, foreign_id: &str) -> anyhow::Result<Option<Arc<Artist>>> {
    let id: Option<i64> = conn
        .query_row(
            "SELECT a.id FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id
              WHERE m.foreign_artist_id = ?1",
            [foreign_id],
            |r| r.get(0),
        )
        .optional()?;
    Ok(match id {
        Some(id) => store::get_artist(conn, id)?.map(Arc::new),
        None => None,
    })
}

/// What an artist takes from its root folder: the path, then `DefaultXxx`.
struct Defaults {
    root: String,
    metadata_profile: i64,
    quality_profile: i64,
    monitor: &'static str,
    new_items: i64,
    tags: Vec<i64>,
}

fn defaults(conn: &Connection, path: &str) -> anyhow::Result<Defaults> {
    let root = best_root_folder(conn, path)?.ok_or_else(|| anyhow!("{path} is not in a root folder"))?;
    Ok(conn.query_row(
        "SELECT default_metadata_profile_id, default_quality_profile_id, default_monitor_option,
                default_new_item_monitor_option, default_tags FROM root_folders WHERE path = ?1",
        [&root],
        |r| {
            Ok(Defaults {
                root: root.clone(),
                metadata_profile: r.get(0)?,
                quality_profile: r.get(1)?,
                monitor: manage::monitor_type_of(r.get(2)?),
                new_items: r.get(3)?,
                tags: serde_json::from_str(&r.get::<_, String>(4)?).unwrap_or_default(),
            })
        },
    )?)
}

/// `AddArtistValidator`, for a path the naming made under a root folder.
fn validate(conn: &Connection, new: &NewArtist) -> anyhow::Result<()> {
    let path = &new.path;
    let exists = |sql: &str, id: i64| conn.prepare(sql)?.exists([id]);
    if !exists(
        "SELECT 1 FROM quality_profiles WHERE id = ?1",
        new.quality_profile_id,
    )? {
        bail!("Quality profile does not exist");
    }
    if !exists(
        "SELECT 1 FROM metadata_profiles WHERE id = ?1",
        new.metadata_profile_id,
    )? {
        bail!("Metadata profile does not exist");
    }
    if crate::store::catalog::list_root_folders(conn)?
        .iter()
        .any(|r| crate::mediafiles::path_equals(&r.path, path))
    {
        bail!("Path '{path}' is already configured as a root folder");
    }
    let bin = crate::store::config::config(conn, "recyclebin")?.unwrap_or_default();
    if !bin.trim().is_empty() {
        if let Some(relationship) = crate::mediafiles::relationship_to(&bin, path) {
            bail!("Path '{path}' is {relationship} configured recycle bin folder");
        }
    }
    if store::all_artist_paths(conn)?
        .iter()
        .any(|(_, p)| crate::mediafiles::is_parent_path(path, p))
    {
        bail!("Path '{path}' is an ancestor of an existing artist");
    }
    Ok(())
}

/// `EnsureArtistAdded`.
fn ensure_artist(
    env: &DecisionEnv,
    server: &Server<'_>,
    release: &ReleaseInfo,
    path: &str,
    events: &mut Vec<MusicImportEvent>,
) -> anyhow::Result<Arc<Artist>> {
    let (foreign, path) = (release.album.artist.foreign_artist_id.clone(), path.to_string());
    let id = foreign.clone();
    let (known, defaults) = env.db.call_blocking(move |conn| {
        Ok(match artist_by_foreign_id(conn, &id)? {
            Some(a) => (Some(a), None),
            None => (None, Some(defaults(conn, &path)?)),
        })
    })?;
    let defaults = match (known, defaults) {
        (Some(artist), _) => return Ok(artist),
        (None, defaults) => defaults.context("no defaults")?,
    };
    tracing::debug!("Adding remote artist [{foreign}][{}]", release.album.artist.name);
    let (metadata, _) = server
        .handle
        .block_on(refresh::artist_info(
            &env.db,
            server.metadata,
            &foreign,
            defaults.metadata_profile,
        ))?
        .ok_or_else(|| anyhow!("An artist with this ID was not found"))?;
    let now = env.now;
    let (artist, added) = env.db.call_blocking(move |conn| {
        // The server may answer under the id the artist was merged into.
        if let Some(artist) = artist_by_foreign_id(conn, &metadata.foreign_artist_id)? {
            return Ok((artist, false));
        }
        let monitored = defaults.monitor != "none";
        let new = NewArtist {
            path: manage::new_artist_path(conn, &defaults.root, &metadata)?,
            monitored,
            monitor_new_items: defaults.new_items,
            quality_profile_id: defaults.quality_profile,
            metadata_profile_id: defaults.metadata_profile,
            tags: defaults.tags,
            add_options: Some(json!({
                "monitor": defaults.monitor,
                "albumsToMonitor": [],
                "monitored": monitored,
                "searchForMissingAlbums": false,
            })),
        };
        validate(conn, &new)?;
        let tx = conn.unchecked_transaction()?;
        let id = manage::insert_artist(&tx, &metadata, &new, now)?;
        let artist = store::get_artist(&tx, id)?.context("the artist just added")?;
        tx.commit()?;
        Ok((Arc::new(artist), true))
    })?;
    if added {
        tracing::info!("Adding Artist {} Path: [{}]", artist.metadata.name, artist.path);
        events.push(MusicImportEvent::ArtistAdded { artist_id: artist.id });
    }
    Ok(artist)
}

/// `EnsureAlbumAdded`: the library's release for the server's one.
fn ensure_album(
    env: &DecisionEnv,
    server: &Server<'_>,
    release: &ReleaseInfo,
    artist: &Artist,
    events: &mut Vec<MusicImportEvent>,
) -> anyhow::Result<Arc<ReleaseInfo>> {
    let library = DbLibrary::new(env.db.clone());
    let album = &release.album;
    let id = match library.album_id_by_foreign_id(&album.foreign_album_id) {
        Some(id) => id,
        None => {
            tracing::debug!(
                "Adding remote album [{}][{}]",
                album.foreign_album_id,
                album.title
            );
            // What the refresh does not write; it reads the rest again.
            let row = RemoteAlbum {
                foreign_album_id: album.foreign_album_id.clone(),
                title: album.title.clone(),
                album_type: album.album_type.clone(),
                images: json!([]),
                ratings: json!({"votes": 0, "value": 0}),
                secondary_types: json!([]),
                ..Default::default()
            };
            let (metadata_id, monitored, now) = (artist.metadata.id, artist.monitored, env.now);
            let id = env.db.call_blocking(move |conn| {
                refresh::insert_album_summary(conn, &row, metadata_id, 0, monitored, now)
            })?;
            match refresh_added(env, server, id) {
                Ok(id) => {
                    events.push(MusicImportEvent::AlbumUpdated { album_id: id });
                    id
                }
                Err(e) => {
                    // The original leaves the row, under no artist.
                    env.db
                        .call_blocking(move |conn| refresh::delete_album_rows(conn, id))?;
                    return Err(e);
                }
            }
        }
    };
    library
        .releases_by_album(id)
        .into_iter()
        .find(|r| r.foreign_release_id == release.foreign_release_id)
        .ok_or_else(|| anyhow!("the album has no release {}", release.foreign_release_id))
}

/// `RefreshAlbumInfo` of an album just added: its id, which is another
/// album's when the server merged the two.
fn refresh_added(env: &DecisionEnv, server: &Server<'_>, id: i64) -> anyhow::Result<i64> {
    let refresh_env = RefreshEnv {
        db: &env.db,
        metadata: server.metadata,
        now: env.now,
        progress: &|_| {},
    };
    let mut told = Vec::new();
    server
        .handle
        .block_on(refresh::refresh_album(&refresh_env, id, None, &mut told))?;
    told.iter()
        .find_map(|e| match e {
            LibraryEvent::AlbumUpdated(id) => Some(*id),
            _ => None,
        })
        .ok_or_else(|| anyhow!("album not found in metadata"))
}
