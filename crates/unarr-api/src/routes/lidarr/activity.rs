//! Activity: `history` (paged, `since`, `artist`), `blocklist` and the
//! queue, which is empty until milestone 6b tracks downloads.

use std::collections::HashMap;

use axum::extract::State;
use axum::http::Uri;
use axum::Json;
use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};
use unarr_core::model::QualityProfile;
use unarr_core::music::store::{self, Album, AlbumRelease, Artist};

use super::resources::{self as res, object, AlbumContext};
use crate::error::{ApiError, ApiResult};
use crate::query::{Binder, Params};
use crate::resources::PagingResource;
use crate::state::AppState;

/// `EntityHistoryEventType`, in declaration order.
const EVENT_TYPES: &[&str] = &[
    "unknown",
    "grabbed",
    "artistFolderImported",
    "trackFileImported",
    "downloadFailed",
    "trackFileDeleted",
    "trackFileRenamed",
    "albumImportIncomplete",
    "downloadImported",
    "trackFileRetagged",
    "downloadIgnored",
];

/// A history row.
struct Row {
    id: i64,
    artist_id: i64,
    album_id: i64,
    track_id: i64,
    source_title: String,
    date: String,
    quality: Value,
    data: Value,
    event_type: i64,
    download_id: Option<String>,
}

fn row(r: &rusqlite::Row) -> rusqlite::Result<Row> {
    let parse = |t: Option<String>| {
        t.and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or(Value::Null)
    };
    Ok(Row {
        id: r.get("id")?,
        artist_id: r.get("artist_id")?,
        album_id: r.get("album_id")?,
        track_id: r.get("track_id")?,
        source_title: r.get("source_title")?,
        date: r.get("date")?,
        quality: parse(r.get("quality")?),
        data: parse(r.get("data")?),
        event_type: r.get::<_, Option<i64>>("event_type")?.unwrap_or(0),
        download_id: r.get("download_id")?,
    })
}

/// What a page of history rows needs besides the rows.
struct Context {
    artists: HashMap<i64, Artist>,
    albums: HashMap<i64, Album>,
    releases: HashMap<i64, Vec<AlbumRelease>>,
    tracks: HashMap<i64, store::Track>,
    profiles: Vec<QualityProfile>,
}

fn context(conn: &Connection, rows: &[Row], albums: bool, tracks: bool) -> anyhow::Result<Context> {
    let mut artist_ids: Vec<i64> = rows.iter().map(|r| r.artist_id).collect();
    artist_ids.sort_unstable();
    artist_ids.dedup();
    let artists = store::artists_by_ids(conn, &artist_ids)?
        .into_iter()
        .map(|a| (a.id, a))
        .collect();
    let (albums, releases) = if albums {
        let mut ids: Vec<i64> = rows.iter().map(|r| r.album_id).collect();
        ids.sort_unstable();
        ids.dedup();
        let found: HashMap<i64, Album> = store::albums_by_ids(conn, &ids)?
            .into_iter()
            .map(|b| (b.id, b))
            .collect();
        (
            found,
            res::releases_by_album(store::releases_of_albums(conn, &ids)?),
        )
    } else {
        (HashMap::new(), HashMap::new())
    };
    let tracks = if tracks {
        let ids: Vec<i64> = rows.iter().map(|r| r.track_id).filter(|id| *id > 0).collect();
        if ids.is_empty() {
            HashMap::new()
        } else {
            let marks = vec!["?"; ids.len()].join(", ");
            store::tracks_where(
                conn,
                &format!("WHERE t.id IN ({marks})"),
                rusqlite::params_from_iter(&ids),
            )?
            .into_iter()
            .map(|t| (t.id, t))
            .collect()
        }
    } else {
        HashMap::new()
    };
    Ok(Context {
        artists,
        albums,
        releases,
        tracks,
        profiles: unarr_core::store::catalog::list_quality_profiles(conn)?,
    })
}

/// `HistoryResource`, with the album, artist and track asked for.
fn history_resource(r: &Row, cx: &Context, include: (bool, bool, bool)) -> Value {
    let artist = cx.artists.get(&r.artist_id);
    let below = artist.is_some_and(|a| {
        cx.profiles
            .iter()
            .find(|p| p.id == a.quality_profile_id)
            .is_some_and(|p| unarr_core::profile::quality_cutoff_not_met(p, res::quality_id(&r.quality)))
    });
    let mut pairs = vec![
        ("albumId", json!(r.album_id)),
        ("artistId", json!(r.artist_id)),
        ("trackId", json!(r.track_id)),
        ("sourceTitle", json!(r.source_title)),
        ("quality", res::quality_resource(&r.quality)),
        ("customFormats", json!([])),
        ("customFormatScore", json!(0)),
        ("qualityCutoffNotMet", json!(below)),
        ("date", res::date(Some(&r.date))),
        ("downloadId", res::text(&r.download_id)),
        (
            "eventType",
            json!(EVENT_TYPES
                .get(r.event_type as usize)
                .copied()
                .unwrap_or("unknown")),
        ),
        (
            "data",
            if r.data.is_object() {
                r.data.clone()
            } else {
                json!({})
            },
        ),
        ("id", json!(r.id)),
    ];
    let (album, with_artist, track) = include;
    if album {
        if let Some(b) = cx.albums.get(&r.album_id) {
            let empty = Vec::new();
            pairs.push((
                "album",
                res::album_resource(
                    b,
                    &AlbumContext {
                        releases: cx.releases.get(&b.id).unwrap_or(&empty),
                        artist: cx.artists.get(&b.artist_id),
                        statistics: None,
                        covers: None,
                    },
                ),
            ));
        }
    }
    if with_artist {
        if let Some(a) = artist {
            pairs.push(("artist", Value::Object(res::artist_plain(a))));
        }
    }
    if track {
        if let Some(t) = cx.tracks.get(&r.track_id) {
            pairs.push(("track", Value::Object(res::track_resource(t, r.artist_id))));
        }
    }
    object(pairs)
}

fn includes(b: &mut Binder) -> (bool, bool, bool) {
    let artist = b.bool("includeArtist", false);
    let album = b.bool("includeAlbum", false);
    let track = b.bool("includeTrack", false);
    (album, artist, track)
}

/// The history's sort keys as the UI sends them, and their columns.
fn history_order(key: &str) -> &'static str {
    match key.to_ascii_lowercase().as_str() {
        "artists.sortname" => "a.sort_name",
        "albums.title" => "b.title",
        "sourcetitle" | "history.sourcetitle" => "h.source_title",
        "eventtype" | "history.eventtype" => "h.event_type",
        // The column's JSON, as the original sorts it.
        "quality" => "h.quality",
        "id" | "history.id" => "h.id",
        _ => "h.date",
    }
}

const HISTORY_KEYS: &[&str] = &[
    "date",
    "history.date",
    "artists.sortName",
    "albums.title",
    "sourceTitle",
    "eventType",
    "quality",
    "id",
];

const HISTORY_FROM: &str =
    "FROM history h JOIN artists a ON a.id = h.artist_id JOIN albums b ON b.id = h.album_id";

/// `GET /history`.
pub async fn history(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let paging = b.paging(HISTORY_KEYS, "date");
    let include = includes(&mut b);
    let event_types = b.ints("eventType");
    let album_id = b.int("albumId");
    let artist_ids = b.ints("artistIds");
    let qualities = b.ints("quality");
    b.finish()?;
    let download_id = p.get("downloadId").filter(|v| !v.is_empty()).map(str::to_string);
    let order = format!(
        "{} {}, h.id {}",
        history_order(&paging.sort_key),
        paging.direction_sql(),
        // Ties keep the rows' order, whatever the direction; by date the id
        // follows it, since rows of one second are told apart by the
        // fraction this schema does not keep.
        if history_order(&paging.sort_key) == "h.date" {
            paging.direction_sql()
        } else {
            "ASC"
        }
    );
    let (page, size) = (paging.page, paging.page_size);
    let (total, rows, cx) = state
        .db()
        .call(move |conn| {
            let mut filters = Vec::new();
            let mut args: Vec<rusqlite::types::Value> = Vec::new();
            if !event_types.is_empty() {
                filters.push(format!(
                    "h.event_type IN ({})",
                    vec!["?"; event_types.len()].join(", ")
                ));
                args.extend(event_types.iter().map(|e| rusqlite::types::Value::Integer(*e)));
            }
            if let Some(album) = album_id {
                filters.push("h.album_id = ?".into());
                args.push(rusqlite::types::Value::Integer(album));
            }
            if let Some(id) = &download_id {
                filters.push("h.download_id = ?".into());
                args.push(rusqlite::types::Value::Text(id.clone()));
            }
            if !artist_ids.is_empty() {
                filters.push(format!(
                    "h.artist_id IN ({})",
                    vec!["?"; artist_ids.len()].join(", ")
                ));
                args.extend(artist_ids.iter().map(|e| rusqlite::types::Value::Integer(*e)));
            }
            if !qualities.is_empty() {
                filters.push(format!(
                    "json_extract(h.quality, '$.quality') IN ({})",
                    vec!["?"; qualities.len()].join(", ")
                ));
                args.extend(qualities.iter().map(|e| rusqlite::types::Value::Integer(*e)));
            }
            let filter = if filters.is_empty() {
                String::new()
            } else {
                format!("WHERE {}", filters.join(" AND "))
            };
            let total: i64 = conn.query_row(
                &format!("SELECT count(*) {HISTORY_FROM} {filter}"),
                rusqlite::params_from_iter(&args),
                |r| r.get(0),
            )?;
            let mut paged = args.clone();
            paged.push(rusqlite::types::Value::Integer(size));
            paged.push(rusqlite::types::Value::Integer((page - 1).max(0) * size));
            let rows: Vec<Row> = conn
                .prepare(&format!(
                    "SELECT h.* {HISTORY_FROM} {filter} ORDER BY {order} LIMIT ? OFFSET ?"
                ))?
                .query_map(rusqlite::params_from_iter(&paged), row)?
                .collect::<Result<_, _>>()?;
            let cx = context(conn, &rows, include.0, include.2)?;
            Ok((total, rows, cx))
        })
        .await?;
    let records: Vec<Value> = rows.iter().map(|r| history_resource(r, &cx, include)).collect();
    let mut out =
        serde_json::to_value(PagingResource::new(&paging, total, records)).map_err(anyhow::Error::from)?;
    if let Some(key) = p.get("sortKey") {
        out["sortKey"] = json!(key);
    }
    Ok(Json(out))
}

/// `GET /history/since?date=&eventType=`: oldest first.
pub async fn history_since(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let include = includes(&mut b);
    let event = b.enum_value("eventType", EVENT_TYPES);
    let since = b.time_or_min("date");
    b.finish()?;
    let since = if since == DateTime::<Utc>::MIN_UTC {
        "0001-01-01T00:00:00Z".into()
    } else {
        unarr_core::time::sql_bound(since)
    };
    let (rows, cx) = state
        .db()
        .call(move |conn| {
            let rows: Vec<Row> = conn
                .prepare(&format!(
                    "SELECT h.* {HISTORY_FROM} WHERE h.date >= ?1 AND (?2 IS NULL OR h.event_type = ?2)
                     ORDER BY h.date, h.id"
                ))?
                .query_map(rusqlite::params![since, event], row)?
                .collect::<Result<_, _>>()?;
            let cx = context(conn, &rows, include.0, include.2)?;
            Ok((rows, cx))
        })
        .await?;
    Ok(Json(
        rows.iter().map(|r| history_resource(r, &cx, include)).collect(),
    ))
}

/// `GET /history/artist?artistId=&albumId=&eventType=`: newest first.
pub async fn history_artist(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let include = includes(&mut b);
    let artist_id = b.int("artistId").unwrap_or(0);
    let album_id = b.int("albumId");
    let event = b.enum_value("eventType", EVENT_TYPES);
    b.finish()?;
    let found = state
        .db()
        .call(move |conn| {
            if store::get_artist(conn, artist_id)?.is_none() {
                return Ok(None);
            }
            let rows: Vec<Row> = match album_id {
                None => conn
                    .prepare(
                        "SELECT h.* FROM history h WHERE h.artist_id = ?1 AND (?2 IS NULL OR h.event_type = ?2)
                         ORDER BY h.date DESC, h.id DESC",
                    )?
                    .query_map(rusqlite::params![artist_id, event], row)?
                    .collect::<Result<_, _>>()?,
                Some(album) => conn
                    .prepare(
                        "SELECT h.* FROM history h JOIN albums b ON b.id = h.album_id
                         WHERE h.album_id = ?1 AND (?2 IS NULL OR h.event_type = ?2) ORDER BY h.date DESC, h.id DESC",
                    )?
                    .query_map(rusqlite::params![album, event], row)?
                    .collect::<Result<_, _>>()?,
            };
            let cx = context(conn, &rows, include.0, include.2)?;
            Ok(Some((rows, cx)))
        })
        .await?;
    let (rows, cx) =
        found.ok_or_else(|| ApiError::ModelNotFound(format!("Artist with ID {artist_id} does not exist")))?;
    Ok(Json(
        rows.iter().map(|r| history_resource(r, &cx, include)).collect(),
    ))
}

/// A blocklist row: id, artist, albums, title, quality, date, protocol,
/// indexer, message.
type BlocklistRow = (
    i64,
    i64,
    String,
    String,
    String,
    Option<String>,
    rusqlite::types::Value,
    Option<String>,
    Option<String>,
);

/// `GET /blocklist`.
pub async fn blocklist(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let mut b = Binder::new(&p, state.personality());
    let paging = b.paging(
        &["date", "blocklist.date", "artists.sortName", "sourceTitle"],
        "date",
    );
    b.finish()?;
    let column = match paging.sort_key.to_ascii_lowercase().as_str() {
        "artists.sortname" => "a.sort_name",
        "sourcetitle" => "l.source_title",
        _ => "l.date",
    };
    let order = format!("{column} {}", if paging.descending { "DESC" } else { "ASC" });
    let (page, size) = (paging.page, paging.page_size);
    let (total, rows, artists) = state
        .db()
        .call(move |conn| {
            let from = "FROM blocklist l JOIN artists a ON a.id = l.artist_id";
            let total: i64 = conn.query_row(&format!("SELECT count(*) {from}"), [], |r| r.get(0))?;
            let rows: Vec<BlocklistRow> = conn.prepare(&format!(
                    "SELECT l.id, l.artist_id, l.album_ids, l.source_title, l.quality, l.date, l.protocol, l.indexer,
                        l.message {from} ORDER BY {order}, l.id LIMIT ?1 OFFSET ?2"
                ))?
                .query_map(rusqlite::params![size, (page - 1).max(0) * size], |r| {
                    Ok((
                        r.get(0)?,
                        r.get(1)?,
                        r.get(2)?,
                        r.get(3)?,
                        r.get(4)?,
                        r.get(5)?,
                        r.get(6)?,
                        r.get(7)?,
                        r.get(8)?,
                    ))
                })?
                .collect::<Result<_, _>>()?;
            let ids: Vec<i64> = rows.iter().map(|r| r.1).collect();
            let artists: HashMap<i64, Artist> = store::artists_by_ids(conn, &ids)?.into_iter().map(|a| (a.id, a)).collect();
            Ok((total, rows, artists))
        })
        .await?;
    let records: Vec<Value> = rows
        .iter()
        .map(
            |(id, artist_id, album_ids, title, quality, date, protocol, indexer, message)| {
                // `DownloadProtocol`, Lidarr 3's protocol by its class name as
                // stored; a number in rows of older releases.
                use rusqlite::types::Value as Sql;
                let protocol = match protocol {
                    Sql::Integer(1) => json!("UsenetDownloadProtocol"),
                    Sql::Integer(2) => json!("TorrentDownloadProtocol"),
                    Sql::Integer(_) => json!("UnknownDownloadProtocol"),
                    Sql::Text(t) => json!(t),
                    _ => Value::Null,
                };
                object(vec![
                    ("artistId", json!(artist_id)),
                    (
                        "albumIds",
                        serde_json::from_str::<Value>(album_ids).unwrap_or(json!([])),
                    ),
                    ("sourceTitle", json!(title)),
                    (
                        "quality",
                        res::quality_resource(&serde_json::from_str(quality).unwrap_or(Value::Null)),
                    ),
                    ("customFormats", json!([])),
                    ("date", res::date(date.as_deref())),
                    ("protocol", protocol),
                    ("indexer", res::text(indexer)),
                    ("message", res::text(message)),
                    (
                        "artist",
                        artists
                            .get(artist_id)
                            .map_or(Value::Null, |a| Value::Object(res::artist_plain(a))),
                    ),
                    ("id", json!(id)),
                ])
            },
        )
        .collect();
    let mut out =
        serde_json::to_value(PagingResource::new(&paging, total, records)).map_err(anyhow::Error::from)?;
    if let Some(key) = p.get("sortKey") {
        out["sortKey"] = json!(key);
    }
    Ok(Json(out))
}

/// `POST /history/failed/{id}`: the history's "Mark as failed"
/// (`FailedDownloadService.MarkAsFailed(historyId)`), answered `{}`.
pub async fn history_mark_failed(
    State(state): State<AppState>,
    axum::extract::Path(id): axum::extract::Path<i64>,
) -> ApiResult<Json<Value>> {
    let failed = unarr_core::music::downloads::failed::mark_history_as_failed(
        state.music_downloads(),
        id,
        false,
        state.now(),
    )
    .await?;
    if failed.is_none() {
        return Err(ApiError::ModelNotFound(format!(
            "EntityHistory with ID {id} does not exist"
        )));
    }
    super::queue::broadcast_queue(&state);
    Ok(Json(json!({})))
}
