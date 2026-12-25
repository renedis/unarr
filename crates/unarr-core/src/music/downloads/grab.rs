//! `DownloadService.DownloadReport`, Lidarr's: a release handed to a
//! client, the grab recorded per album in the history
//! (`EntityHistoryService`) and once in the download history.

use chrono::{DateTime, Duration, Utc};
use serde_json::{json, Value};

use super::tracked::download_event;
use super::MusicDownloads;
use crate::decision::SeedConfiguration;
use crate::downloadclients::{
    download_release, Client, ClientError, DownloadClientDefinition, DownloadError, GrabRequest,
};
use crate::downloads::failed::pascal;
use crate::downloads::grab::{file_flag_names, format_double, release_json};
use crate::downloads::{GrabError, Grabbed};
use crate::indexers::{IndexerDefinition, IndexerService};
use crate::model::{Protocol, ProviderKind};
use crate::music::decision::{protocol_name, RemoteAlbum};

pub async fn download_report(
    downloads: &MusicDownloads,
    remote: &RemoteAlbum,
    download_client_id: Option<i64>,
    now: DateTime<Utc>,
) -> Result<Grabbed, GrabError> {
    let artist = remote
        .artist
        .as_ref()
        .ok_or_else(|| GrabError::Other(anyhow::anyhow!("remoteAlbum.Artist must not be null")))?;
    if remote.albums.is_empty() {
        return Err(GrabError::Other(anyhow::anyhow!(
            "remoteAlbum.Albums must have items"
        )));
    }
    let clients = downloads.clients();
    let release = &remote.release;
    let definition = match download_client_id {
        Some(id) => clients
            .find(id)
            .await?
            .filter(|d| d.enable)
            .ok_or_else(|| GrabError::NoClient("Sequence contains no matching element".into()))?,
        None => {
            let filter_blocked = release.pending_release_reason
                == Some(crate::downloads::pending::PendingReleaseReason::DownloadClientUnavailable);
            match clients
                .get_download_client(
                    release.protocol,
                    release.indexer_id,
                    filter_blocked,
                    &artist.tags,
                    now,
                )
                .await?
            {
                Ok(Some(d)) => d,
                Ok(None) => {
                    return Err(GrabError::NoClient(format!(
                        "{} Download client isn't configured yet",
                        protocol_name(release.protocol)
                    )))
                }
                Err(e) => return Err(GrabError::NoClient(e.0)),
            }
        }
    };
    let indexer = if release.indexer_id > 0 {
        let id = release.indexer_id;
        downloads
            .db()
            .call(move |conn| crate::store::providers::get_provider(conn, ProviderKind::Indexer, id))
            .await?
            .as_ref()
            .and_then(IndexerDefinition::from_provider)
    } else {
        None
    };
    // `SeedConfigProvider.GetSeedConfiguration`: a discography seeds as
    // long as the indexer's discography seed time says.
    let seed = match (&indexer, release.protocol) {
        (Some(i), Protocol::Torrent) => Some(SeedConfiguration {
            ratio: i.settings.seed_criteria.seed_ratio,
            seed_time_minutes: if remote.parsed.as_ref().is_some_and(|p| p.discography) {
                i.settings.seed_criteria.season_pack_seed_time
            } else {
                i.settings.seed_criteria.seed_time
            },
        }),
        _ => None,
    };
    let artist_id = artist.id;
    let blocklisted: Vec<String> = downloads
        .db()
        .call(move |conn| {
            let mut stmt =
                conn.prepare("SELECT torrent_info_hash FROM blocklist WHERE artist_id = ?1 AND torrent_info_hash IS NOT NULL")?;
            let rows = stmt.query_map([artist_id], |r| r.get::<_, String>(0))?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .await?;
    let context = clients.context(now).await?;
    let client = Client::new(&definition, &context);
    let indexers = IndexerService::new(downloads.db().clone());
    let request = GrabRequest {
        release,
        recent: remote.is_recent_album(now),
        seed: seed.as_ref(),
        source: remote.release_source,
        noun: "album",
    };
    let download_id = match download_release(&client, &request, indexer.as_ref(), &blocklisted).await {
        Ok(id) => {
            clients.record_success(definition.id).await;
            if release.indexer_id > 0 {
                indexers.record_success(release.indexer_id, None).await;
            }
            id
        }
        Err(DownloadError::ReleaseDownload(m)) => {
            if release.indexer_id > 0 {
                indexers
                    .record_failure(release.indexer_id, Duration::zero(), now)
                    .await;
            }
            return Err(GrabError::ReleaseDownload(m));
        }
        Err(DownloadError::ReleaseUnavailable(m)) | Err(DownloadError::ReleaseBlocked(m)) => {
            return Err(GrabError::ReleaseUnavailable(m))
        }
        Err(DownloadError::Client(ClientError::Rejected(m))) => return Err(GrabError::ReleaseDownload(m)),
        Err(DownloadError::Client(e)) => return Err(GrabError::Client(e)),
        Err(DownloadError::InvalidNzb(m)) => return Err(GrabError::Client(ClientError::Other(m))),
    };
    tracing::info!(
        artist = %artist.metadata.name,
        client = %definition.name,
        indexer = %release.indexer,
        title = %release.title,
        "report sent to the download client"
    );
    let download_id = Some(download_id).filter(|id| !id.trim().is_empty());
    // The client has the release from here on, whatever becomes of the
    // bookkeeping: the original publishes `AlbumGrabbedEvent` and logs its
    // handlers' failures.
    if let Err(e) = record_grab(downloads, remote, &definition, download_id.as_deref(), now).await {
        tracing::error!(title = %release.title, error = %format!("{e:#}"), "the grab was sent to the client but its history could not be written");
    }
    // `NotificationService.Handle(AlbumGrabbedEvent)`.
    if let Some(notifier) = downloads.notifier() {
        let grab = crate::music::notifications::GrabInfo {
            remote,
            client_name: &definition.name,
            client_type: definition.kind.display_name(),
            download_id: download_id.as_deref(),
        };
        notifier.on_grab(&grab, now).await;
    }
    downloads.grabbed(remote.album_ids());
    // `PendingReleaseService.Handle(AlbumGrabbedEvent)`.
    let grabbed = remote.clone();
    if let Err(e) = downloads
        .db()
        .call(move |conn| super::pending::remove_grabbed(conn, &grabbed))
        .await
    {
        tracing::error!(title = %release.title, error = %format!("{e:#}"), "the pending releases of the grabbed albums could not be dropped");
    }
    downloads.mark_dirty();
    // `DownloadMonitoringService.Handle(AlbumGrabbedEvent)`.
    if let Some(queue) = downloads.commands() {
        if let Err(e) = queue
            .push(
                crate::commands::CommandBody::RefreshMonitoredDownloads,
                crate::commands::CommandPriority::High,
                crate::commands::CommandTrigger::Unspecified,
                now,
            )
            .await
        {
            tracing::warn!(error = %e, "failed to queue the refresh of the downloads");
        }
    }
    Ok(Grabbed {
        download_id,
        client: definition,
    })
}

/// `AlbumGrabbedEvent` as the history (one row per album) and the
/// download history record it.
async fn record_grab(
    downloads: &MusicDownloads,
    remote: &RemoteAlbum,
    definition: &DownloadClientDefinition,
    download_id: Option<&str>,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let data = grab_history_data(remote, definition, now);
    let remote = remote.clone();
    let definition = definition.clone();
    let download_id = download_id.map(String::from);
    let date = crate::time::format_utc_precise(now);
    downloads
        .db()
        .call(move |conn| {
            let tx = conn.transaction()?;
            let quality = json!({
                "quality": remote.quality().quality_id,
                "revision": {
                    "version": remote.quality().version,
                    "real": remote.quality().real,
                    "isRepack": remote.quality().is_repack,
                },
            });
            for album in remote.albums.iter() {
                let id = crate::store::sequence::next_id(&tx, "history")?;
                tx.execute(
                    "INSERT INTO history (id, artist_id, album_id, track_id, source_title, date, quality, data, event_type, download_id)
                     VALUES (?9, ?1, ?2, 0, ?3, ?4, ?5, ?6, ?7, ?8)",
                    rusqlite::params![
                        album.album.artist_id,
                        album.album.id,
                        remote.release.title,
                        date,
                        quality.to_string(),
                        data.to_string(),
                        crate::music::decision::history_event::GRABBED,
                        download_id,
                        id,
                    ],
                )?;
            }
            // Clients that report no id leave no download history.
            if let Some(download_id) = &download_id {
                let artist = remote.artist.as_ref().expect("checked by the caller");
                let id = crate::store::sequence::next_id(&tx, "download_history")?;
                tx.execute(
                    "INSERT INTO download_history (id, event_type, artist_id, download_id, source_title, date, protocol,
                        indexer_id, download_client_id, release, data)
                     VALUES (?11, ?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
                    rusqlite::params![
                        download_event::GRABBED,
                        artist.id,
                        download_id,
                        remote.release.title,
                        date,
                        protocol_name(remote.release.protocol),
                        remote.release.indexer_id,
                        definition.id,
                        release_json(&remote.release).to_string(),
                        json!({
                            "indexer": remote.release.indexer,
                            "downloadClient": definition.kind.display_name(),
                            "downloadClientName": definition.name,
                            "customFormatScore": remote.custom_format_score.to_string(),
                        })
                        .to_string(),
                        id,
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
}

/// The `data` of a `Grabbed` history row, every value a string as the
/// original keeps them.
pub fn grab_history_data(
    remote: &RemoteAlbum,
    definition: &DownloadClientDefinition,
    now: DateTime<Utc>,
) -> Value {
    let release = &remote.release;
    let age = now - release.publish_date;
    let mut data = json!({
        "indexer": release.indexer,
        "nzbInfoUrl": release.info_url,
        "releaseGroup": remote.parsed.as_ref().and_then(|p| p.release_group.clone()),
        "age": age.num_days().to_string(),
        "ageHours": format_double(age.num_milliseconds() as f64 / 3_600_000.0),
        "ageMinutes": format_double(age.num_milliseconds() as f64 / 60_000.0),
        "publishedDate": release.publish_date.format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        "downloadClient": definition.kind.display_name(),
        "size": release.size.to_string(),
        "downloadUrl": release.download_url,
        "guid": release.guid,
        "protocol": protocol_name(release.protocol),
        "downloadForced": if remote.download_allowed { "False" } else { "True" },
        "customFormatScore": remote.custom_format_score.to_string(),
        "releaseSource": pascal(remote.release_source.as_str()),
        "indexerFlags": file_flag_names(release.indexer_flags),
    });
    if let Some(hash) = remote
        .parsed
        .as_ref()
        .map(|p| p.release_hash.as_str())
        .filter(|h| !h.trim().is_empty())
    {
        data["releaseHash"] = json!(hash);
    }
    // `release is TorrentInfo`: a pushed release is a plain `ReleaseInfo`.
    if release.protocol == Protocol::Torrent && !release.guid.starts_with("PUSH-") {
        data["torrentInfoHash"] = json!(release.info_hash);
    }
    data
}
