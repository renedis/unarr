//! `TrackedDownload` and `TrackedDownloadService.TrackDownload`, Lidarr's:
//! an item a client reports, matched back to the artist and albums it is
//! for, through its title or the history of its grab.

use std::sync::Arc;

use chrono::{DateTime, Utc};
use rusqlite::Connection;

use crate::downloadclients::{DownloadClientDefinition, DownloadClientItem};
use crate::downloads::grab::parse_flag_names;
use crate::downloads::{StatusMessage, TrackedDownloadState, TrackedDownloadStatus};
use crate::indexers::rss::ReleaseInfo;
use crate::model::Protocol;
use crate::music::decision::mapping::{get_albums, get_artist};
use crate::music::decision::{history_event, library_albums, parse_date, MusicLookup, RemoteAlbum};
use crate::music::parser::{parse_album_title, parse_album_title_with_search_criteria};
use crate::music::store;

/// `DownloadHistoryEventType`, as Lidarr numbers it.
pub mod download_event {
    pub const GRABBED: i64 = 1;
    pub const IMPORTED: i64 = 2;
    pub const FAILED: i64 = 3;
    pub const IGNORED: i64 = 4;
    pub const FILE_IMPORTED: i64 = 5;
    pub const IMPORT_INCOMPLETE: i64 = 6;
}

#[derive(Debug, Clone, PartialEq)]
pub struct TrackedAlbumDownload {
    pub download_client: i64,
    pub item: DownloadClientItem,
    pub state: TrackedDownloadState,
    pub status: TrackedDownloadStatus,
    /// Shared with the queue items made of it.
    pub remote: Option<Arc<RemoteAlbum>>,
    pub status_messages: Vec<StatusMessage>,
    pub protocol: Protocol,
    pub indexer: Option<String>,
    pub added: Option<DateTime<Utc>>,
    pub is_trackable: bool,
    /// Its place in the clients' last answers: the queue's order where its
    /// sort ties, as the original's list of tracked downloads keeps it.
    pub order: usize,
    /// `downloadForced` of the grab's history row.
    pub download_forced: bool,
}

impl TrackedAlbumDownload {
    pub fn new(definition: &DownloadClientDefinition, item: DownloadClientItem) -> TrackedAlbumDownload {
        TrackedAlbumDownload {
            download_client: definition.id,
            protocol: definition.protocol(),
            item,
            state: TrackedDownloadState::Downloading,
            status: TrackedDownloadStatus::Ok,
            remote: None,
            status_messages: Vec::new(),
            indexer: None,
            added: None,
            is_trackable: true,
            order: 0,
            download_forced: false,
        }
    }

    /// `Warn(message)`.
    pub fn warn(&mut self, message: impl Into<String>) {
        self.status = TrackedDownloadStatus::Warning;
        self.status_messages = vec![StatusMessage {
            title: self.item.title.clone(),
            messages: vec![message.into()],
        }];
    }

    pub fn download_id(&self) -> &str {
        &self.item.download_id
    }
}

/// `GetStateFromHistory`.
fn state_from_history(event: i64) -> TrackedDownloadState {
    match event {
        download_event::IMPORTED => TrackedDownloadState::Imported,
        download_event::FAILED => TrackedDownloadState::Failed,
        download_event::IGNORED => TrackedDownloadState::Ignored,
        download_event::IMPORT_INCOMPLETE => TrackedDownloadState::ImportFailed,
        _ => TrackedDownloadState::Downloading,
    }
}

/// A history row of a download, newest first.
#[derive(Debug, Clone)]
pub struct DownloadHistoryRow {
    pub artist_id: i64,
    pub album_id: i64,
    pub event_type: i64,
    pub source_title: String,
    pub date: DateTime<Utc>,
    pub data: serde_json::Value,
}

/// `HistoryService.FindByDownloadId`, newest first.
pub fn history_by_download_id(
    conn: &Connection,
    download_id: &str,
) -> anyhow::Result<Vec<DownloadHistoryRow>> {
    let mut stmt = conn.prepare_cached(
        "SELECT artist_id, album_id, coalesce(event_type, 0), source_title, date, data FROM history
          WHERE download_id = ?1 ORDER BY date DESC, id DESC",
    )?;
    let rows = stmt.query_map([download_id], |r| {
        Ok(DownloadHistoryRow {
            artist_id: r.get(0)?,
            album_id: r.get(1)?,
            event_type: r.get(2)?,
            source_title: r.get(3)?,
            date: parse_date(&r.get::<_, String>(4)?).unwrap_or_default(),
            data: serde_json::from_str(&r.get::<_, String>(5)?).unwrap_or_default(),
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// The latest download history event of a download, with its data.
fn latest_download_history(
    conn: &Connection,
    download_id: &str,
) -> anyhow::Result<Option<(i64, serde_json::Value)>> {
    let mut stmt = conn.prepare_cached(
        "SELECT event_type, data FROM download_history WHERE download_id = ?1
          ORDER BY date DESC, id DESC LIMIT 1",
    )?;
    let mut rows = stmt.query([download_id])?;
    Ok(match rows.next()? {
        Some(r) => {
            let data: Option<String> = r.get(1)?;
            Some((
                r.get(0)?,
                data.and_then(|d| serde_json::from_str(&d).ok())
                    .unwrap_or_default(),
            ))
        }
        None => None,
    })
}

/// `ParsingService.Map(parsedAlbumInfo)`: the artist and albums a title
/// names.
pub fn map_by_title(
    lookup: &dyn MusicLookup,
    parsed: crate::music::parser::ParsedAlbumInfo,
) -> anyhow::Result<RemoteAlbum> {
    let mut remote = RemoteAlbum::new(ReleaseInfo::default());
    if let Some(artist) = get_artist(lookup, &parsed, None)? {
        remote.albums = get_albums(lookup, &parsed, &artist, None)?.into();
        remote.artist = Some(Arc::new(artist));
    }
    remote.parsed = Some(parsed);
    Ok(remote)
}

/// `ParsingService.Map(parsedAlbumInfo, artistId, albumIds)`.
fn map_by_ids(
    conn: &Connection,
    parsed: crate::music::parser::ParsedAlbumInfo,
    artist_id: i64,
    album_ids: &[i64],
) -> anyhow::Result<RemoteAlbum> {
    let mut remote = RemoteAlbum::new(ReleaseInfo::default());
    remote.artist = store::get_artist(conn, artist_id)?.map(Arc::new);
    remote.albums = library_albums(conn, store::albums_by_ids(conn, album_ids)?)?.into();
    remote.parsed = Some(parsed);
    Ok(remote)
}

/// `TrackDownload`: the tracked download for an item, the existing one
/// when it is past downloading.
pub fn track(
    conn: &Connection,
    lookup: &dyn MusicLookup,
    definition: &DownloadClientDefinition,
    item: DownloadClientItem,
    existing: Option<TrackedAlbumDownload>,
) -> anyhow::Result<TrackedAlbumDownload> {
    if let Some(mut existing) = existing {
        if existing.state != TrackedDownloadState::Downloading {
            existing.item = item;
            existing.is_trackable = true;
            return Ok(existing);
        }
    }
    let mut tracked = TrackedAlbumDownload::new(definition, item);
    let history = history_by_download_id(conn, tracked.download_id())?;
    let mut parsed = parse_album_title(&tracked.item.title);
    if let Some(p) = parsed.clone() {
        tracked.remote = Some(Arc::new(map_by_title(lookup, p)?));
    }
    let download_history = latest_download_history(conn, tracked.download_id())?;
    if let Some((event, data)) = download_history {
        tracked.state = state_from_history(event);
        if event == download_event::IMPORT_INCOMPLETE {
            let messages: Vec<StatusMessage> = data["statusMessages"]
                .as_str()
                .and_then(|m| serde_json::from_str::<Vec<serde_json::Value>>(m).ok())
                .unwrap_or_default()
                .iter()
                .map(|m| StatusMessage {
                    title: m["title"].as_str().unwrap_or("").to_string(),
                    messages: m["messages"]
                        .as_array()
                        .map(|a| a.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                        .unwrap_or_default(),
                })
                .collect();
            tracked.status = TrackedDownloadStatus::Warning;
            tracked.status_messages = messages;
        }
    }
    if let Some(first) = history.first() {
        let grabbed = history.iter().find(|h| h.event_type == history_event::GRABBED);
        tracked.indexer = grabbed.and_then(|g| g.data["indexer"].as_str()).map(String::from);
        tracked.added = grabbed.map(|g| g.date);
        tracked.download_forced = grabbed
            .and_then(|g| g.data["downloadForced"].as_str())
            .is_some_and(|f| f.eq_ignore_ascii_case("true"));
        let unmatched = parsed.is_none()
            || tracked
                .remote
                .as_ref()
                .is_none_or(|r| r.artist.is_none() || r.albums.is_empty());
        if unmatched {
            let mut album_ids: Vec<i64> = Vec::new();
            for h in history.iter().filter(|h| h.event_type == history_event::GRABBED) {
                if !album_ids.contains(&h.album_id) {
                    album_ids.push(h.album_id);
                }
            }
            parsed = parse_album_title(&first.source_title);
            if parsed.is_none() {
                let artist = store::get_artist(conn, first.artist_id)?;
                let album = store::get_album(conn, first.album_id)?;
                if let (Some(artist), Some(album)) = (artist, album) {
                    parsed = parse_album_title_with_search_criteria(
                        &first.source_title,
                        &artist.metadata.name,
                        &[album.title],
                    );
                }
            }
            if let Some(p) = parsed.clone() {
                tracked.remote = Some(Arc::new(map_by_ids(conn, p, first.artist_id, &album_ids)?));
            }
        }
        if let Some(remote) = &mut tracked.remote {
            if let Some(flags) = grabbed
                .and_then(|g| g.data["indexerFlags"].as_str())
                .and_then(parse_flag_names)
            {
                Arc::make_mut(remote).release.indexer_flags = flags;
            }
        }
    }
    if tracked.remote.is_none() {
        tracing::trace!(title = %tracked.item.title, "no album found for the download");
    }
    Ok(tracked)
}
