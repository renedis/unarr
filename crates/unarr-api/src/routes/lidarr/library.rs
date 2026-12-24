//! The library's reads: `artist`, `album`, `track`, `trackfile`,
//! `wanted/missing`, `wanted/cutoff` and `calendar`, as Lidarr's
//! controllers answer them on the rows of [`unarr_core::music::store`].

use std::collections::HashMap;

use axum::extract::{Path, State};
use axum::http::Uri;
use axum::Json;
use rusqlite::Connection;
use serde_json::{json, Value};
use unarr_core::model::QualityProfile;
use unarr_core::music::store::{self, Album, AlbumRelease, Artist, Statistics};
use unarr_core::store::paging::Paging;

use super::resources::{self as res, AlbumContext};
use crate::error::{ApiError, ApiResult};
use crate::query::{Binder, Params};
use crate::resources::PagingResource;
use crate::state::AppState;

fn not_found(entity: &str, id: i64) -> ApiError {
    ApiError::ModelNotFound(format!("{entity} with ID {id} does not exist"))
}

fn now_text(state: &AppState) -> String {
    unarr_core::time::format_utc(state.now())
}

/// The statistics of every album (`album id → (artist id, counts)`), or of
/// one artist's.
fn album_stats(
    conn: &Connection,
    artist_id: Option<i64>,
    now: &str,
) -> anyhow::Result<HashMap<i64, (i64, Statistics)>> {
    Ok(store::album_statistics(conn, artist_id, now)?
        .into_iter()
        .map(|(artist, album, s)| (album, (artist, s)))
        .collect())
}

/// An artist's sums over its albums' rows; `None` when it has none.
fn artist_stats(stats: &HashMap<i64, (i64, Statistics)>, artist_id: i64) -> Option<Statistics> {
    let mut out: Option<Statistics> = None;
    for (artist, s) in stats.values() {
        if *artist != artist_id {
            continue;
        }
        let o = out.get_or_insert_with(Statistics::default);
        o.album_count += 1;
        o.track_file_count += s.track_file_count;
        o.track_count += s.track_count;
        o.total_track_count += s.total_track_count;
        o.size_on_disk += s.size_on_disk;
    }
    out
}

/// Everything a page of artists needs, read in one call.
struct ArtistData {
    artists: Vec<Artist>,
    stats: HashMap<i64, (i64, Statistics)>,
    /// Per artist metadata id: (next, last) monitored album.
    next_last: HashMap<i64, (Option<Album>, Option<Album>)>,
    releases: HashMap<i64, Vec<AlbumRelease>>,
    roots: Vec<String>,
}

fn read_artists(
    conn: &Connection,
    artists: Vec<Artist>,
    now: &str,
    one: Option<i64>,
) -> anyhow::Result<ArtistData> {
    let stats = album_stats(conn, one, now)?;
    // `GetLastAlbumsByArtistMetadataId` / `GetNextAlbumsByArtistMetadataId`.
    let mut next_last: HashMap<i64, (Option<Album>, Option<Album>)> = HashMap::new();
    let filter = match one {
        Some(_) => "AND b.artist_metadata_id = ?2",
        None => "AND ?2 IS NULL",
    };
    let metadata_id = one.and_then(|_| artists.first().map(|a| a.metadata.id));
    let last = store::albums_where(
        conn,
        &format!(
            "JOIN (SELECT artist_metadata_id AS mid, max(release_date) AS d FROM albums
                   WHERE monitored = 1 AND release_date < ?1 GROUP BY artist_metadata_id) x
               ON x.mid = b.artist_metadata_id AND x.d = b.release_date
             WHERE 1 = 1 {filter} ORDER BY b.id"
        ),
        rusqlite::params![now, metadata_id],
    )?;
    let next = store::albums_where(
        conn,
        &format!(
            "JOIN (SELECT artist_metadata_id AS mid, min(release_date) AS d FROM albums
                   WHERE monitored = 1 AND release_date > ?1 GROUP BY artist_metadata_id) x
               ON x.mid = b.artist_metadata_id AND x.d = b.release_date
             WHERE 1 = 1 {filter} ORDER BY b.id"
        ),
        rusqlite::params![now, metadata_id],
    )?;
    for b in last {
        let entry = next_last.entry(b.artist_metadata_id).or_default();
        if entry.1.is_none() {
            entry.1 = Some(b);
        }
    }
    for b in next {
        let entry = next_last.entry(b.artist_metadata_id).or_default();
        if entry.0.is_none() {
            entry.0 = Some(b);
        }
    }
    let ids: Vec<i64> = next_last
        .values()
        .flat_map(|(n, l)| n.iter().chain(l.iter()).map(|b| b.id))
        .collect();
    let releases = res::releases_by_album(store::releases_of_albums(conn, &ids)?);
    let roots = unarr_core::store::catalog::list_root_folders(conn)?
        .into_iter()
        .map(|r| r.path)
        .collect();
    Ok(ArtistData {
        artists,
        stats,
        next_last,
        releases,
        roots,
    })
}

/// `RootFolderService.GetBestRootFolderPath`: the longest root folder that
/// is the path or holds it, else the path's parent.
fn best_root_folder(roots: &[String], path: &str) -> String {
    let trimmed = |p: &str| p.trim_end_matches('/').to_string();
    let path_t = trimmed(path);
    roots
        .iter()
        .map(|r| trimmed(r))
        .filter(|r| path_t == *r || path_t.starts_with(&format!("{r}/")))
        .max_by_key(|r| r.len())
        .map(|r| roots.iter().find(|o| trimmed(o) == r).cloned().unwrap_or(r))
        .unwrap_or_else(|| match path_t.rfind('/') {
            Some(0) => "/".into(),
            Some(at) => path_t[..at].to_string(),
            None => String::new(),
        })
}

fn artist_resource(state: &AppState, a: &Artist, data: &ArtistData, zero_stats: bool) -> Value {
    let mut out = res::artist_plain(a);
    out.insert(
        "images".into(),
        res::local_images(
            &a.metadata.images,
            state.url_base(),
            &state.runtime().media_cover_dir,
            &a.id.to_string(),
        ),
    );
    out.insert(
        "rootFolderPath".into(),
        json!(best_root_folder(&data.roots, &a.path)),
    );
    let nested = |b: &Option<Album>| -> Value {
        match b {
            None => Value::Null,
            Some(b) => {
                let empty = Vec::new();
                res::album_resource(
                    b,
                    &AlbumContext {
                        releases: data.releases.get(&b.id).unwrap_or(&empty),
                        artist: Some(a),
                        statistics: None,
                        covers: None,
                    },
                )
            }
        }
    };
    if let Some((next, last)) = data.next_last.get(&a.metadata.id) {
        out.insert("nextAlbum".into(), nested(next));
        out.insert("lastAlbum".into(), nested(last));
    }
    match artist_stats(&data.stats, a.id) {
        Some(s) => {
            out.insert("statistics".into(), res::statistics(&s, true));
        }
        None if zero_stats => {
            out.insert("statistics".into(), res::statistics(&Statistics::default(), true));
        }
        None => {}
    }
    Value::Object(out)
}

/// A `Guid` as .NET reads one from a query (32 hex digits, with or
/// without dashes, braces or parentheses), written as `Guid.ToString()`.
fn guid(v: &str) -> Option<String> {
    let t = v.trim();
    let t = t
        .strip_prefix('{')
        .and_then(|t| t.strip_suffix('}'))
        .or_else(|| t.strip_prefix('(').and_then(|t| t.strip_suffix(')')))
        .unwrap_or(t);
    let hex: String = match t.len() {
        32 => t.to_string(),
        36 if [8, 13, 18, 23].iter().all(|&i| t.as_bytes()[i] == b'-') => t.replace('-', ""),
        _ => return None,
    };
    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let h = hex.to_ascii_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// `GET /artist[?mbId=]`.
pub async fn artists(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mb_id = match p.get("mbId").filter(|v| !v.is_empty()) {
        Some(v) => match guid(v) {
            Some(id) => Some(id),
            None => {
                let mut b = Binder::new(&p, state.personality());
                b.refuse_value("mbId", v);
                b.finish()?;
                None
            }
        },
        None => None,
    };
    let now = now_text(&state);
    let data = state
        .db()
        .call(move |conn| {
            let artists = match &mb_id {
                Some(id) => store::find_artist(conn, id)?.into_iter().collect(),
                None => store::list_artists(conn)?,
            };
            read_artists(conn, artists, &now, None)
        })
        .await?;
    Ok(Json(
        data.artists
            .iter()
            .map(|a| artist_resource(&state, a, &data, false))
            .collect(),
    ))
}

/// `GET /artist/{id}`.
pub async fn artist(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let now = now_text(&state);
    let data = state
        .db()
        .call(move |conn| {
            let artist = store::get_artist(conn, id)?;
            artist
                .map(|a| read_artists(conn, vec![a], &now, Some(id)))
                .transpose()
        })
        .await?
        .ok_or_else(|| not_found("Artist", id))?;
    Ok(Json(artist_resource(&state, &data.artists[0], &data, true)))
}

/// What album resources need: their releases, artists and statistics.
struct AlbumData {
    albums: Vec<Album>,
    releases: HashMap<i64, Vec<AlbumRelease>>,
    artists: HashMap<i64, Artist>,
    stats: HashMap<i64, (i64, Statistics)>,
}

fn read_albums(conn: &Connection, albums: Vec<Album>, now: &str, whole: bool) -> anyhow::Result<AlbumData> {
    let ids: Vec<i64> = albums.iter().map(|b| b.id).collect();
    let releases = if whole {
        res::releases_by_album(store::all_releases(conn)?)
    } else {
        res::releases_by_album(store::releases_of_albums(conn, &ids)?)
    };
    let mut artist_ids: Vec<i64> = albums.iter().map(|b| b.artist_id).filter(|id| *id > 0).collect();
    artist_ids.sort_unstable();
    artist_ids.dedup();
    let artists = store::artists_by_ids(conn, &artist_ids)?
        .into_iter()
        .map(|a| (a.id, a))
        .collect();
    // A whole library's counts in one pass; a few albums' by their ids.
    let stats = if whole || albums.len() > 500 {
        album_stats(conn, None, now)?
    } else {
        store::album_statistics_of(conn, &ids, now)?
            .into_iter()
            .map(|(artist, album, s)| (album, (artist, s)))
            .collect()
    };
    Ok(AlbumData {
        albums,
        releases,
        artists,
        stats,
    })
}

fn album_top(state: &AppState, b: &Album, data: &AlbumData) -> Value {
    let empty = Vec::new();
    res::album_resource(
        b,
        &AlbumContext {
            releases: data.releases.get(&b.id).unwrap_or(&empty),
            artist: data.artists.get(&b.artist_id),
            statistics: Some(data.stats.get(&b.id).map(|(_, s)| s)),
            covers: Some((state.url_base(), &state.runtime().media_cover_dir)),
        },
    )
}

fn albums_out(state: &AppState, data: &AlbumData) -> Vec<Value> {
    data.albums.iter().map(|b| album_top(state, b, data)).collect()
}

/// A list of albums written one album at a time: a whole library's is
/// some 16 MB of JSON, which as one tree of values would take ten times
/// that while it is built.
fn albums_body(state: &AppState, data: &AlbumData) -> axum::response::Response {
    use axum::response::IntoResponse;
    let mut body = Vec::with_capacity(data.albums.len() * 4096);
    body.push(b'[');
    for (i, b) in data.albums.iter().enumerate() {
        if i > 0 {
            body.push(b',');
        }
        // Writing a `Value` into a `Vec` cannot fail.
        let _ = serde_json::to_writer(&mut body, &album_top(state, b, data));
    }
    body.push(b']');
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "application/json; charset=utf-8",
        )],
        body,
    )
        .into_response()
}

/// `GET /album`: by artist, by MusicBrainz id, by ids, or all of them.
pub async fn albums(State(state): State<AppState>, uri: Uri) -> ApiResult<axum::response::Response> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let artist_id = b.int("artistId");
    let album_ids = b.ints("albumIds");
    let all_artist = b.bool("includeAllArtistAlbums", false);
    b.finish()?;
    let foreign = p
        .get("foreignAlbumId")
        .filter(|v| !v.is_empty())
        .map(str::to_string);
    let now = now_text(&state);
    let data = state
        .db()
        .call(move |conn| {
            let (albums, whole) = if let Some(artist_id) = artist_id {
                (
                    store::albums_where(conn, "WHERE a.id = ?1 ORDER BY b.id", [artist_id])?,
                    false,
                )
            } else if let Some(foreign) = foreign {
                let found = store::albums_where(conn, "WHERE b.foreign_album_id = ?1", [&foreign])?;
                match found.into_iter().next() {
                    None => (Vec::new(), false),
                    Some(album) if all_artist => {
                        (store::albums_of_metadata(conn, album.artist_metadata_id)?, false)
                    }
                    Some(album) => (vec![album], false),
                }
            } else if !album_ids.is_empty() {
                let found = store::albums_by_ids(conn, &album_ids)?;
                let mut wanted = album_ids.clone();
                wanted.sort_unstable();
                wanted.dedup();
                anyhow::ensure!(
                    found.len() == wanted.len(),
                    "Expected query to return {} rows but returned {}",
                    wanted.len(),
                    found.len()
                );
                (found, false)
            } else {
                (
                    store::albums_where(conn, "WHERE a.id IS NOT NULL ORDER BY b.id", [])?,
                    true,
                )
            };
            read_albums(conn, albums, &now, whole)
        })
        .await
        .map_err(|e| ApiError::ServerMessage(e.to_string()))?;
    Ok(albums_body(&state, &data))
}

/// `GET /album/{id}`.
pub async fn album(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let now = now_text(&state);
    let data = state
        .db()
        .call(move |conn| {
            store::get_album(conn, id)?
                .map(|b| read_albums(conn, vec![b], &now, false))
                .transpose()
        })
        .await?
        .ok_or_else(|| not_found("Album", id))?;
    Ok(Json(album_top(&state, &data.albums[0], &data)))
}

/// Per album of `album_ids`, its artist's id and quality profile: only the
/// albums asked for, a few hundred at a time.
pub(crate) fn album_artists(
    conn: &Connection,
    album_ids: &[i64],
) -> anyhow::Result<HashMap<i64, (i64, i64)>> {
    let mut ids = album_ids.to_vec();
    ids.sort_unstable();
    ids.dedup();
    let mut out = HashMap::new();
    for chunk in ids.chunks(500) {
        let marks = vec!["?"; chunk.len()].join(", ");
        let mut stmt = conn.prepare(&format!(
            "SELECT b.id, a.id, a.quality_profile_id FROM albums b
             JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id WHERE b.id IN ({marks})"
        ))?;
        let rows = stmt.query_map(rusqlite::params_from_iter(chunk), |r| {
            Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?, r.get::<_, i64>(2)?)))
        })?;
        for row in rows {
            let (album, artist) = row?;
            out.insert(album, artist);
        }
    }
    Ok(out)
}

/// `GET /track`: by artist, release, album or ids.
pub async fn tracks(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let artist_id = b.int("artistId");
    let album_id = b.int("albumId");
    let release_id = b.int("albumReleaseId");
    let track_ids = b.ints("trackIds");
    b.finish()?;
    if artist_id.is_none() && album_id.is_none() && release_id.is_none() && track_ids.is_empty() {
        return Err(ApiError::BadRequest(
            "One of artistId, albumId, albumReleaseId or trackIds must be provided".into(),
        ));
    }
    let rows = state
        .db()
        .call(move |conn| {
            let tracks = if let (Some(artist), None) = (artist_id, album_id) {
                store::tracks_where(
                    conn,
                    "JOIN albums b ON b.id = r.album_id JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
                     WHERE r.monitored = 1 AND a.id = ?1 ORDER BY t.id",
                    [artist],
                )?
            } else if let Some(release) = release_id {
                store::tracks_where(conn, "WHERE t.album_release_id = ?1 ORDER BY t.id", [release])?
            } else if let Some(album) = album_id {
                store::tracks_where(conn, "WHERE r.monitored = 1 AND r.album_id = ?1 ORDER BY t.id", [album])?
            } else {
                let marks = vec!["?"; track_ids.len()].join(", ");
                let found = store::tracks_where(
                    conn,
                    &format!("WHERE t.id IN ({marks}) ORDER BY t.id"),
                    rusqlite::params_from_iter(&track_ids),
                )?;
                let mut wanted = track_ids.clone();
                wanted.sort_unstable();
                wanted.dedup();
                anyhow::ensure!(
                    found.len() == wanted.len(),
                    "Expected query to return {} rows but returned {}",
                    wanted.len(),
                    found.len()
                );
                found
            };
            let albums: Vec<i64> = tracks.iter().map(|t| t.album_id).collect();
            let artists = album_artists(conn, &albums)?;
            Ok((tracks, artists))
        })
        .await
        .map_err(|e| ApiError::ServerMessage(e.to_string()))?;
    let (tracks, artists) = rows;
    Ok(Json(
        tracks
            .iter()
            .map(|t| {
                Value::Object(res::track_resource(
                    t,
                    artists.get(&t.album_id).map_or(0, |(artist, _)| *artist),
                ))
            })
            .collect(),
    ))
}

/// Whether a file's quality is below its artist's profile's cutoff.
pub(crate) fn below_cutoff(profiles: &[QualityProfile], profile_id: i64, quality: &Value) -> bool {
    profiles
        .iter()
        .find(|p| p.id == profile_id)
        .is_some_and(|p| unarr_core::profile::quality_cutoff_not_met(p, res::quality_id(quality)))
}

/// `GET /track/{id}`: with its file and its artist.
pub async fn track(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let found = state
        .db()
        .call(move |conn| {
            let Some(t) = store::get_track(conn, id)? else {
                return Ok(None);
            };
            let artist_id = album_artists(conn, &[t.album_id])?
                .get(&t.album_id)
                .map_or(0, |(artist, _)| *artist);
            let artist = store::get_artist(conn, artist_id)?;
            let file = if t.track_file_id > 0 {
                store::get_track_file(conn, t.track_file_id)?
            } else {
                None
            };
            let profiles = unarr_core::store::catalog::list_quality_profiles(conn)?;
            Ok(Some((t, artist_id, artist, file, profiles)))
        })
        .await?;
    let (t, artist_id, artist, file, profiles) = found.ok_or_else(|| not_found("Track", id))?;
    let mut out = res::track_resource(&t, artist_id);
    if let Some(f) = &file {
        let below = artist
            .as_ref()
            .is_some_and(|a| below_cutoff(&profiles, a.quality_profile_id, &f.quality));
        out.insert(
            "trackFile".into(),
            res::track_file_resource(f, Some((artist_id, below))),
        );
    }
    if let Some(a) = &artist {
        out.insert("artist".into(), Value::Object(res::artist_plain(a)));
    }
    Ok(Json(Value::Object(out)))
}

/// `GET /trackfile`: by artist, albums, ids, or those mapped to no track.
pub async fn track_files(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let artist_id = b.int("artistId");
    let file_ids = b.ints("trackFileIds");
    let album_ids = b.ints("albumId");
    let unmapped = b.nullable_bool("unmapped");
    b.finish()?;
    if artist_id.is_none() && file_ids.is_empty() && album_ids.is_empty() && unmapped.is_none() {
        return Err(ApiError::BadRequest(
            "artistId, albumId, trackFileIds or unmapped must be provided".into(),
        ));
    }
    // Through the track's file index: a file of a monitored release.
    let monitored_files = "EXISTS (SELECT 1 FROM tracks t JOIN album_releases r ON r.id = t.album_release_id
        WHERE t.track_file_id = f.id AND r.monitored = 1)";
    let found = state
        .db()
        .call(move |conn| {
            let files = if unmapped == Some(true) {
                store::track_files_where(
                    conn,
                    "WHERE f.id NOT IN (SELECT track_file_id FROM tracks) ORDER BY f.id",
                    [],
                )?
            } else if let (Some(artist), true) = (artist_id, album_ids.is_empty()) {
                if store::get_artist(conn, artist)?.is_none() {
                    return Ok(Err(not_found("Artist", artist)));
                }
                store::track_files_where(
                    conn,
                    &format!(
                        "JOIN albums b ON b.id = f.album_id JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
                         WHERE a.id = ?1 AND {monitored_files} ORDER BY f.id"
                    ),
                    [artist],
                )?
            } else if !album_ids.is_empty() {
                let mut out = Vec::new();
                for album in &album_ids {
                    if store::get_album(conn, *album)?.is_none() {
                        return Ok(Err(not_found("Album", *album)));
                    }
                    out.extend(store::track_files_where(
                        conn,
                        &format!("WHERE f.album_id = ?1 AND {monitored_files} ORDER BY f.id"),
                        [album],
                    )?);
                }
                out
            } else if file_ids.is_empty() {
                // `unmapped=false` alone: the original's `Get` of no ids.
                Vec::new()
            } else {
                let marks = vec!["?"; file_ids.len()].join(", ");
                let found = store::track_files_where(
                    conn,
                    &format!("WHERE f.id IN ({marks}) ORDER BY f.id"),
                    rusqlite::params_from_iter(&file_ids),
                )?;
                let mut wanted = file_ids.clone();
                wanted.sort_unstable();
                wanted.dedup();
                anyhow::ensure!(
                    found.len() == wanted.len(),
                    "Expected query to return {} rows but returned {}",
                    wanted.len(),
                    found.len()
                );
                found
            };
            let profiles = unarr_core::store::catalog::list_quality_profiles(conn)?;
            let albums: Vec<i64> = files.iter().map(|f| f.album_id).collect();
            let artists = album_artists(conn, &albums)?;
            Ok(Ok((files, artists, profiles)))
        })
        .await??;
    let (files, artists, profiles) = found;
    Ok(Json(
        files
            .iter()
            .map(|f| {
                let artist = artists
                    .get(&f.album_id)
                    .filter(|_| f.album_id > 0)
                    .map(|(id, profile)| (*id, below_cutoff(&profiles, *profile, &f.quality)));
                res::track_file_resource(f, artist)
            })
            .collect(),
    ))
}

/// `GET /trackfile/{id}`.
pub async fn track_file(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let found = state
        .db()
        .call(move |conn| {
            let Some(file) = store::get_track_file(conn, id)? else {
                return Ok(None);
            };
            let artists = album_artists(conn, &[file.album_id])?;
            let profiles = unarr_core::store::catalog::list_quality_profiles(conn)?;
            Ok(Some((file, artists, profiles)))
        })
        .await?;
    let (f, artists, profiles) = found.ok_or_else(|| not_found("TrackFile", id))?;
    let artist = artists
        .get(&f.album_id)
        .map(|(aid, profile)| (*aid, below_cutoff(&profiles, *profile, &f.quality)));
    let mut out = res::track_file_resource(&f, artist);
    // `audioTags`: the tags read from the file on disk, as the original's
    // controller reads them on each request; a file it cannot read gives
    // the quality of its name.
    let path = std::path::PathBuf::from(&f.path);
    let tags = tokio::task::spawn_blocking(move || unarr_core::music::tags::read_tags(&path))
        .await
        .map_err(|e| anyhow::anyhow!("reading tags: {e}"))?;
    if let Value::Object(o) = &mut out {
        o.insert(
            "audioTags".into(),
            unarr_core::music::tags::parsed_track_info_resource(&tags),
        );
    }
    Ok(Json(out))
}

/// The sort keys the wanted lists take, as the UI sends them, and their
/// columns.
fn wanted_order(key: &str) -> &'static str {
    match key.to_ascii_lowercase().as_str() {
        "artists.sortname" => "a.sort_name",
        "albums.title" | "title" => "b.title",
        "albums.id" | "id" => "b.id",
        _ => "b.release_date",
    }
}

const WANTED_KEYS: &[&str] = &[
    "releaseDate",
    "albums.releaseDate",
    "artists.sortName",
    "albums.title",
    "Albums.Id",
];

/// `GET /wanted/missing`.
pub async fn missing(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    wanted(state, uri, false).await
}

/// `GET /wanted/cutoff`.
pub async fn cutoff(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    wanted(state, uri, true).await
}

async fn wanted(state: AppState, uri: Uri, cutoff: bool) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let default_key = if cutoff { "Albums.Id" } else { "releaseDate" };
    let paging: Paging = b.paging(WANTED_KEYS, default_key);
    let _ = b.bool("includeArtist", false);
    let monitored = b.bool("monitored", true);
    b.finish()?;
    let now = now_text(&state);
    let monitored_filter = if monitored {
        "b.monitored = 1 AND a.monitored = 1"
    } else {
        "(b.monitored = 0 OR a.monitored = 0)"
    };
    let order = format!(
        "{} {}",
        wanted_order(&paging.sort_key),
        if paging.descending { "DESC" } else { "ASC" }
    );
    let (page, size) = (paging.page, paging.page_size);
    let found = state
        .db()
        .call(move |conn| {
            let profiles = unarr_core::store::catalog::list_quality_profiles(conn)?;
            let mut below: Vec<(i64, Vec<i64>)> = profiles
                .iter()
                .map(|p| (p.id, unarr_core::profile::qualities_below_cutoff(p)))
                .filter(|(_, q)| !q.is_empty())
                .collect();
            below.sort_unstable();
            if cutoff && below.is_empty() {
                return Ok(None);
            }
            let condition = if cutoff {
                // The files of a monitored release whose quality is below
                // its artist's profile's cutoff.
                let alternatives: Vec<String> = below
                    .iter()
                    .map(|(profile, qualities)| {
                        let list: Vec<String> = qualities.iter().map(i64::to_string).collect();
                        format!(
                            "(a.quality_profile_id = {profile} AND json_extract(f.quality, '$.quality') IN ({}))",
                            list.join(", ")
                        )
                    })
                    .collect();
                format!("({})", alternatives.join(" OR "))
            } else {
                "f.id IS NULL AND b.release_date <= ?1".to_string()
            };
            // The join order is fixed (`CROSS JOIN`): from the artists down,
            // each step through an index. Left to itself, SQLite scans the
            // quarter of a million tracks first.
            let from = format!(
                "FROM artists a CROSS JOIN albums b ON a.artist_metadata_id = b.artist_metadata_id
                 CROSS JOIN album_releases r ON r.album_id = b.id AND r.monitored = 1
                 CROSS JOIN tracks t ON t.album_release_id = r.id
                 LEFT JOIN track_files f ON f.id = t.track_file_id
                 WHERE {condition} AND {monitored_filter} AND ?1 IS NOT NULL"
            );
            let total: i64 = conn.query_row(&format!("SELECT count(DISTINCT b.id) {from}"), [&now], |r| r.get(0))?;
            let ids: Vec<i64> = conn
                .prepare(&format!(
                    "SELECT b.id {from} GROUP BY b.id, a.sort_name ORDER BY {order} LIMIT ?2 OFFSET ?3"
                ))?
                .query_map(rusqlite::params![now, size, (page - 1).max(0) * size], |r| r.get(0))?
                .collect::<Result<_, _>>()?;
            let albums = store::albums_by_ids(conn, &ids)?;
            let by_id: HashMap<i64, Album> = albums.into_iter().map(|b| (b.id, b)).collect();
            let ordered = ids.iter().filter_map(|id| by_id.get(id).cloned()).collect();
            Ok(Some((total, read_albums(conn, ordered, &now, false)?)))
        })
        .await?;
    let Some((total, data)) = found else {
        // No profile has a quality below its cutoff: nothing is asked of
        // the database, and the page names no sort key.
        let mut out = serde_json::to_value(PagingResource::<Value>::new(&paging, 0, Vec::new()))
            .map_err(anyhow::Error::from)?;
        if let Value::Object(o) = &mut out {
            o.remove("sortKey");
        }
        return Ok(Json(out));
    };
    let records = albums_out(&state, &data);
    let mut out =
        serde_json::to_value(PagingResource::new(&paging, total, records)).map_err(anyhow::Error::from)?;
    if let Value::Object(o) = &mut out {
        // The original echoes the key as it was sent.
        o.insert("sortKey".into(), json!(p.get("sortKey").unwrap_or(default_key)));
    }
    Ok(Json(out))
}

/// The tags of `?tags=`: ids, or labels.
pub fn tag_filter(conn: &Connection, tags: &str) -> Result<Vec<i64>, ApiError> {
    let all = unarr_core::store::catalog::list_tags(conn).map_err(ApiError::from)?;
    let mut out = Vec::new();
    for token in tags.split(',').map(str::trim).filter(|t| !t.is_empty()) {
        if token.bytes().all(|b| b.is_ascii_digit()) {
            let id: i64 = token.parse().unwrap_or(0);
            if !all.iter().any(|t| t.id == id) {
                return Err(not_found("Tag", id));
            }
            out.push(id);
        } else {
            match all.iter().find(|t| t.label.eq_ignore_ascii_case(token)) {
                Some(t) => out.push(t.id),
                None => {
                    return Err(ApiError::ServerMessage(format!(
                        "Didn't find tag with label {token}"
                    )))
                }
            }
        }
    }
    Ok(out)
}

/// The albums released between two instants, with their artists, as the
/// calendar and its feed read them.
pub fn calendar_albums(
    conn: &Connection,
    start: &str,
    end: &str,
    unmonitored: bool,
    tags: &[i64],
) -> anyhow::Result<Vec<Album>> {
    let monitored = if unmonitored {
        ""
    } else {
        "AND b.monitored = 1 AND a.monitored = 1"
    };
    let albums = store::albums_where(
        conn,
        &format!(
            "WHERE a.id IS NOT NULL AND b.release_date >= ?1 AND b.release_date <= ?2 {monitored}
             ORDER BY b.release_date, b.id"
        ),
        [start, end],
    )?;
    if tags.is_empty() {
        return Ok(albums);
    }
    let artists: HashMap<i64, Vec<i64>> = store::list_artists(conn)?
        .into_iter()
        .map(|a| (a.id, a.tags))
        .collect();
    Ok(albums
        .into_iter()
        .filter(|b| {
            artists
                .get(&b.artist_id)
                .is_some_and(|t| t.iter().any(|x| tags.contains(x)))
        })
        .collect())
}

/// `GET /calendar`.
pub async fn calendar(State(state): State<AppState>, uri: Uri) -> ApiResult<axum::response::Response> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let unmonitored = b.bool("unmonitored", false);
    let _ = b.bool("includeArtist", false);
    let (start, end) = (b.time("start"), b.time("end"));
    b.finish()?;
    let today = state
        .now()
        .date_naive()
        .and_hms_opt(0, 0, 0)
        .unwrap_or_default()
        .and_utc();
    let start = start.unwrap_or(today);
    let end = end.unwrap_or(today + chrono::Duration::days(2));
    let tags = p.get("tags").unwrap_or("").to_string();
    let now = now_text(&state);
    let data = state
        .db()
        .call(move |conn| {
            let tags = match tag_filter(conn, &tags) {
                Ok(t) => t,
                Err(e) => return Ok(Err(e)),
            };
            let albums = calendar_albums(
                conn,
                &unarr_core::time::sql_bound(start),
                &unarr_core::time::sql_bound(end),
                unmonitored,
                &tags,
            )?;
            Ok(Ok(read_albums(conn, albums, &now, false)?))
        })
        .await??;
    Ok(albums_body(&state, &data))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_best_root_folder_holds_the_path() {
        let roots = vec!["/music".to_string(), "/music/classical".to_string()];
        assert_eq!(best_root_folder(&roots, "/music/Ane Brun"), "/music");
        assert_eq!(
            best_root_folder(&roots, "/music/classical/Bach"),
            "/music/classical"
        );
        assert_eq!(best_root_folder(&roots, "/elsewhere/Artist"), "/elsewhere");
    }
}
