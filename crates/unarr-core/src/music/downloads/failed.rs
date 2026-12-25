//! What happens to an album download that failed or was waved off:
//! Lidarr's `FailedDownloadService`, `IgnoredDownloadService`,
//! `RedownloadFailedDownloadService` and the rows their events leave in
//! the history, the blocklist and the download history.

use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::{json, Value};

use super::tracked::{download_event, history_by_download_id, DownloadHistoryRow, TrackedAlbumDownload};
use super::MusicDownloads;
use crate::downloadclients::DownloadItemStatus;
use crate::downloads::grab::parse_flag_names;
use crate::downloads::TrackedDownloadState;
use crate::music::decision::{history_event, parse_date};

/// `DownloadFailedEvent`.
#[derive(Debug, Clone, PartialEq)]
pub struct AlbumDownloadFailed {
    pub artist_id: i64,
    pub album_ids: Vec<i64>,
    pub skip_redownload: bool,
    pub interactive: bool,
}

/// The grabs of a download, newest first.
fn grabbed_history(conn: &Connection, download_id: &str) -> anyhow::Result<Vec<DownloadHistoryRow>> {
    Ok(history_by_download_id(conn, download_id)?
        .into_iter()
        .filter(|h| h.event_type == history_event::GRABBED)
        .collect())
}

/// `FailedDownloadService.Check`: an encrypted or failed item of a grab
/// becomes `DownloadFailedPending`.
pub fn check(conn: &Connection, t: &mut TrackedAlbumDownload) -> anyhow::Result<()> {
    if t.state != TrackedDownloadState::Downloading {
        return Ok(());
    }
    if t.item.is_encrypted || t.item.status == DownloadItemStatus::Failed {
        if grabbed_history(conn, t.download_id())?.is_empty() {
            t.warn(if t.item.is_encrypted {
                "Download is encrypted and wasn't grabbed by Lidarr, skipping automatic download handling"
            } else {
                "Download has failed wasn't grabbed by Lidarr, skipping automatic download handling"
            });
            return Ok(());
        }
        t.state = TrackedDownloadState::FailedPending;
    }
    Ok(())
}

/// `ProcessFailed`.
pub async fn process_failed(
    downloads: &MusicDownloads,
    t: &mut TrackedAlbumDownload,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<AlbumDownloadFailed>> {
    if t.state != TrackedDownloadState::FailedPending {
        return Ok(None);
    }
    let mut failure = "Failed download detected".to_string();
    if t.item.is_encrypted {
        failure = "Encrypted download detected".into();
    } else if t.item.status == DownloadItemStatus::Failed {
        if let Some(m) = t.item.message.as_deref().filter(|m| !m.trim().is_empty()) {
            failure = m.to_string();
        }
    }
    let event = publish(downloads, Some(t), &failure, false, now).await?;
    t.state = TrackedDownloadState::Failed;
    Ok(event)
}

/// `MarkAsFailed(trackedDownload, skipRedownload)`: from the queue.
pub async fn mark_as_failed(
    downloads: &MusicDownloads,
    t: &TrackedAlbumDownload,
    skip_redownload: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<AlbumDownloadFailed>> {
    publish(
        downloads,
        Some(t),
        "Manually marked as failed",
        skip_redownload,
        now,
    )
    .await
}

/// `MarkAsFailed(historyId, skipRedownload)`: from the history. `None`
/// when the history row does not exist.
pub async fn mark_history_as_failed(
    downloads: &MusicDownloads,
    history_id: i64,
    skip_redownload: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<AlbumDownloadFailed>> {
    let found = downloads
        .db()
        .call(move |conn| history_item(conn, "id = ?1", rusqlite::params![history_id]))
        .await?;
    let Some(history) = found else {
        return Ok(None);
    };
    publish_event(
        downloads,
        Origin::History(history),
        "Manually marked as failed",
        skip_redownload,
        now,
    )
    .await
}

/// The history row a `DownloadFailedEvent` is made from.
#[derive(Debug, Clone)]
struct HistoryItem {
    id: i64,
    artist_id: i64,
    album_id: i64,
    event_type: i64,
    source_title: String,
    quality: String,
    data: Value,
    download_id: Option<String>,
}

fn history_item(
    conn: &Connection,
    filter: &str,
    params: impl rusqlite::Params,
) -> anyhow::Result<Option<HistoryItem>> {
    use rusqlite::OptionalExtension;
    Ok(conn
        .query_row(
            &format!(
                "SELECT id, artist_id, album_id, coalesce(event_type, 0), source_title, quality, data, download_id
                   FROM history WHERE {filter} ORDER BY date DESC, id DESC LIMIT 1"
            ),
            params,
            |r| {
                Ok(HistoryItem {
                    id: r.get(0)?,
                    artist_id: r.get(1)?,
                    album_id: r.get(2)?,
                    event_type: r.get(3)?,
                    source_title: r.get::<_, Option<String>>(4)?.unwrap_or_default(),
                    quality: r.get(5)?,
                    data: serde_json::from_str(&r.get::<_, String>(6)?).unwrap_or_default(),
                    download_id: r.get(7)?,
                })
            },
        )
        .optional()?)
}

/// Where a failure comes from: a tracked download (the queue, the
/// monitor) or a history row (the history's "Mark as failed").
enum Origin {
    Tracked(TrackedAlbumDownload),
    History(HistoryItem),
}

async fn publish(
    downloads: &MusicDownloads,
    t: Option<&TrackedAlbumDownload>,
    message: &str,
    skip_redownload: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<AlbumDownloadFailed>> {
    let Some(t) = t.cloned() else {
        return Ok(None);
    };
    publish_event(downloads, Origin::Tracked(t), message, skip_redownload, now).await
}

/// `PublishDownloadFailedEvent` and its handlers: a `downloadFailed` row
/// per album, the blocklist row, the download history row (for a tracked
/// download only), and the search again.
async fn publish_event(
    downloads: &MusicDownloads,
    origin: Origin,
    message: &str,
    skip_redownload: bool,
    now: DateTime<Utc>,
) -> anyhow::Result<Option<AlbumDownloadFailed>> {
    let message = message.to_string();
    let tracked = match &origin {
        Origin::Tracked(t) => Some(t.clone()),
        Origin::History(_) => None,
    };
    let event = downloads
        .db()
        .call(move |conn| {
            let (item, album_ids, t) = match origin {
                Origin::Tracked(t) => {
                    // `GetGrabbedHistory(downloadId)`, newest first: the
                    // event is made from the first.
                    let grabbed = grabbed_history(conn, t.download_id())?;
                    if grabbed.is_empty() {
                        return Ok(None);
                    }
                    let mut album_ids: Vec<i64> = Vec::new();
                    for h in &grabbed {
                        if !album_ids.contains(&h.album_id) {
                            album_ids.push(h.album_id);
                        }
                    }
                    let Some(item) = history_item(
                        conn,
                        "download_id = ?1 AND event_type = ?2",
                        rusqlite::params![t.download_id(), history_event::GRABBED],
                    )?
                    else {
                        return Ok(None);
                    };
                    (item, album_ids, Some(t))
                }
                Origin::History(item) => {
                    let album_ids = match item.download_id.as_deref().filter(|d| !d.trim().is_empty()) {
                        None => vec![item.album_id],
                        Some(download_id) => {
                            // The row itself first when it is a grab, then
                            // the download's grabs, each once.
                            let mut ids = Vec::new();
                            if item.event_type == history_event::GRABBED {
                                ids.push(item.album_id);
                            }
                            for h in grabbed_history(conn, download_id)? {
                                if !ids.contains(&h.album_id) {
                                    ids.push(h.album_id);
                                }
                            }
                            ids
                        }
                    };
                    (item, album_ids, None)
                }
            };
            let data = &item.data;
            let text = |key: &str| data[key].as_str().map(String::from);
            let date = crate::time::format_utc_precise(now);
            let tx = conn.transaction()?;
            let remote = t.as_ref().and_then(|t| t.remote.as_ref());
            let release_group = remote
                .and_then(|r| r.parsed.as_ref())
                .and_then(|p| p.release_group.clone())
                .or_else(|| text("releaseGroup"));
            let size = t
                .as_ref()
                .map(|t| t.item.total_size.to_string())
                .or_else(|| text("size"));
            // A tracked download's release has no indexer of its own (the
            // original keeps the grab's on the tracked download): the
            // grab's data then names it.
            let indexer = remote
                .map(|r| r.release.indexer.clone())
                .filter(|i| !i.is_empty())
                .or_else(|| text("indexer"));
            for album_id in &album_ids {
                let id = crate::store::sequence::next_id(&tx, "history")?;
                let row: Value = json!({
                    "downloadClient": text("downloadClient"),
                    "message": message,
                    "releaseGroup": release_group,
                    "size": size,
                    "indexer": indexer,
                });
                tx.execute(
                    "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type, download_id)
                     VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        id,
                        item.artist_id,
                        album_id,
                        item.source_title,
                        date,
                        item.quality,
                        row.to_string(),
                        history_event::DOWNLOAD_FAILED,
                        item.download_id,
                    ],
                )?;
            }
            // `BlocklistService.Handle(DownloadFailedEvent)`: by the
            // protocol the row's data names. The original parses
            // `publishedDate` unguarded: without one its handler throws
            // and no row is written, the others' rows stand.
            let protocol = text("protocol").unwrap_or_default();
            if protocol == "UsenetDownloadProtocol" || protocol == "TorrentDownloadProtocol" {
                match text("publishedDate").as_deref().and_then(parse_date) {
                    None => tracing::warn!(
                        history = item.id,
                        "no publishedDate in the history row: the failed release is not blocklisted"
                    ),
                    Some(published) => {
                        let torrent_hash = if protocol != "TorrentDownloadProtocol" {
                            None
                        } else {
                            match &t {
                                Some(t) if t.protocol == crate::model::Protocol::Torrent => {
                                    Some(t.item.download_id.clone())
                                }
                                _ => text("torrentInfoHash"),
                            }
                        };
                        let id = crate::store::sequence::next_id(&tx, "blocklist")?;
                        tx.execute(
                            "INSERT INTO blocklist (id, artist_id, album_ids, source_title, quality, date, published_date, size,
                                protocol, indexer, message, torrent_info_hash, indexer_flags)
                             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13)",
                            rusqlite::params![
                                id,
                                item.artist_id,
                                serde_json::to_string(&album_ids)?,
                                item.source_title,
                                item.quality,
                                date,
                                crate::time::format_utc_precise(published),
                                text("size").and_then(|s| s.parse::<i64>().ok()).unwrap_or(0),
                                protocol,
                                text("indexer"),
                                message,
                                torrent_hash,
                                text("indexerFlags").as_deref().and_then(parse_flag_names).unwrap_or(0),
                            ],
                        )?;
                    }
                }
            }
            // `DownloadHistoryService`: an unknown download is not tracked.
            if let Some(t) = &t {
                let id = crate::store::sequence::next_id(&tx, "download_history")?;
                tx.execute(
                    "INSERT INTO download_history (id, event_type, artist_id, download_id, source_title, date, protocol,
                        indexer_id, download_client_id, release, data)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL, ?9)",
                    rusqlite::params![
                        id,
                        download_event::FAILED,
                        item.artist_id,
                        item.download_id,
                        item.source_title,
                        date,
                        crate::music::decision::protocol_name(t.protocol),
                        t.download_client,
                        json!({
                            "downloadClient": t.item.client.kind.display_name(),
                            "downloadClientName": t.item.client.name,
                        })
                        .to_string(),
                    ],
                )?;
            }
            tx.commit()?;
            // `NotificationService.Handle(DownloadFailedEvent)` reads the
            // tracked download's artist.
            let notice = crate::music::notifications::DownloadFailedInfo {
                artist_id: remote.and_then(|r| r.artist.as_ref()).map(|a| a.id),
                download_id: item.download_id.clone(),
                download_client: text("downloadClient"),
                quality: crate::music::decision::quality_of(
                    &serde_json::from_str(&item.quality).unwrap_or(Value::Null),
                ),
                source_title: item.source_title.clone(),
                message: message.clone(),
            };
            Ok(Some((
                AlbumDownloadFailed {
                    artist_id: item.artist_id,
                    album_ids,
                    skip_redownload,
                    interactive: text("releaseSource").as_deref() == Some("InteractiveSearch"),
                },
                notice,
            )))
        })
        .await?;
    let (event, notice) = match event {
        Some((event, notice)) => (Some(event), Some(notice)),
        None => (None, None),
    };
    if let (Some(notice), Some(notifier)) = (&notice, downloads.notifier()) {
        notifier.on_download_failure(notice, now).await;
    }
    // `DownloadEventHub.Handle(DownloadFailedEvent)`: a tracked item not
    // yet removed goes from its client when the client says so.
    if let (Some(_), Some(t)) = (&event, &tracked) {
        if !t.item.removed && t.item.can_be_removed {
            remove_failed_from_client(downloads, t, now).await;
        }
    }
    if let Some(event) = &event {
        redownload(downloads, event, now).await;
    }
    Ok(event)
}

/// `RemoveFromDownloadClient`, when the client's `RemoveFailedDownloads`
/// is on; a failure is logged.
async fn remove_failed_from_client(downloads: &MusicDownloads, t: &TrackedAlbumDownload, now: DateTime<Utc>) {
    let clients = downloads.clients();
    let definition = match clients.find(t.download_client).await {
        Ok(Some(d)) if d.remove_failed_downloads => d,
        Ok(_) => return,
        Err(e) => {
            tracing::warn!(error = %e, "unable to read the download client of a failed download");
            return;
        }
    };
    let context = match clients.context(now).await {
        Ok(c) => c,
        Err(e) => {
            tracing::warn!(error = %e, "unable to reach the download client of a failed download");
            return;
        }
    };
    let client = crate::downloadclients::Client::new(&definition, &context);
    if let Err(e) = client.remove(&t.item, true).await {
        tracing::warn!(title = %t.item.title, error = %e.exception(), "Couldn't remove item from client");
    }
}

/// `RedownloadFailedDownloadService.Handle(DownloadFailedEvent)`.
pub async fn redownload(downloads: &MusicDownloads, event: &AlbumDownloadFailed, now: DateTime<Utc>) {
    if event.skip_redownload {
        return;
    }
    let config = downloads
        .db()
        .call(|conn| {
            let flag = |key: &str| -> anyhow::Result<bool> {
                Ok(crate::store::config::config(conn, key)?
                    .map(|v| v.eq_ignore_ascii_case("true"))
                    .unwrap_or(true))
            };
            Ok((
                flag("AutoRedownloadFailed")?,
                flag("AutoRedownloadFailedFromInteractiveSearch")?,
            ))
        })
        .await;
    let Ok((auto, interactive)) = config else {
        return;
    };
    if !auto || (event.interactive && !interactive) {
        return;
    }
    let Some(queue) = downloads.commands() else {
        return;
    };
    let artist_id = event.artist_id;
    let album_count = downloads
        .db()
        .call(move |conn| {
            Ok(conn.query_row(
                "SELECT count(*) FROM albums b JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
                  WHERE a.id = ?1",
                [artist_id],
                |r| r.get::<_, i64>(0),
            )?)
        })
        .await
        .unwrap_or(0);
    let body = if event.album_ids.len() > 1 && event.album_ids.len() as i64 == album_count {
        crate::commands::CommandBody::ArtistSearch { artist_id }
    } else {
        crate::commands::CommandBody::AlbumSearch {
            album_ids: event.album_ids.clone(),
        }
    };
    if let Err(e) = queue
        .push(
            body,
            crate::commands::CommandPriority::Normal,
            crate::commands::CommandTrigger::Unspecified,
            now,
        )
        .await
    {
        tracing::warn!(error = %e, "failed to queue the search after a failed download");
    }
}

/// `IgnoredDownloadService.IgnoreDownload`: `false` when the artist is
/// unknown.
pub async fn ignore_download(
    downloads: &MusicDownloads,
    t: &TrackedAlbumDownload,
    now: DateTime<Utc>,
) -> anyhow::Result<bool> {
    let Some(remote) = t.remote.clone() else {
        return Ok(false);
    };
    let Some(artist) = remote.artist.clone() else {
        return Ok(false);
    };
    let t = t.clone();
    downloads
        .db()
        .call(move |conn| {
            let date = crate::time::format_utc_precise(now);
            let tx = conn.transaction()?;
            let quality = remote.quality();
            let quality = json!({
                "quality": quality.quality_id,
                "revision": {"version": quality.version, "real": quality.real, "isRepack": quality.is_repack},
            });
            for album in remote.albums.iter() {
                let id = crate::store::sequence::next_id(&tx, "history")?;
                tx.execute(
                    "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type, download_id)
                     VALUES (?1, ?2, ?3, 0, ?4, ?5, ?6, ?7, ?8, ?9)",
                    rusqlite::params![
                        id,
                        artist.id,
                        album.album.id,
                        t.item.title,
                        date,
                        quality.to_string(),
                        json!({
                            "downloadClient": t.item.client.kind.display_name(),
                            "message": "Manually ignored",
                        })
                        .to_string(),
                        history_event::DOWNLOAD_IGNORED,
                        t.item.download_id,
                    ],
                )?;
            }
            let id = crate::store::sequence::next_id(&tx, "download_history")?;
            tx.execute(
                "INSERT INTO download_history (id, event_type, artist_id, download_id, source_title, date, protocol,
                    indexer_id, download_client_id, release, data)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, 0, ?8, NULL, ?9)",
                rusqlite::params![
                    id,
                    download_event::IGNORED,
                    artist.id,
                    t.item.download_id,
                    t.item.title,
                    date,
                    crate::music::decision::protocol_name(t.protocol),
                    t.download_client,
                    json!({
                        "downloadClient": t.item.client.kind.display_name(),
                        "downloadClientName": t.item.client.name,
                    })
                    .to_string(),
                ],
            )?;
            tx.commit()?;
            Ok(true)
        })
        .await
}
