//! Lidarr's pending releases (`PendingReleaseService`): approved releases
//! a delay profile holds back, or that no client could take, kept with
//! what they were parsed as until they are grabbed or replaced.

use chrono::{DateTime, Utc};
use rusqlite::Connection;
use serde_json::json;

use crate::downloads::pending::PendingReleaseReason;
use crate::indexers::rss::ReleaseInfo;
use crate::music::decision::{parse_date, MusicDecision, RemoteAlbum};

/// A stored pending release.
#[derive(Debug, Clone)]
pub struct PendingAlbum {
    pub id: i64,
    pub artist_id: i64,
    pub album_ids: Vec<i64>,
    pub release: ReleaseInfo,
    pub reason: PendingReleaseReason,
    pub added: DateTime<Utc>,
}

/// The release as the row keeps it; a shape this port does not know is
/// skipped.
fn read_release(text: &str) -> Option<ReleaseInfo> {
    serde_json::from_str(text).ok()
}

fn rows(conn: &Connection, filter: &str, args: impl rusqlite::Params) -> anyhow::Result<Vec<PendingAlbum>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT id, artist_id, release, parsed_album_info, reason, added FROM pending_releases {filter} ORDER BY id"
    ))?;
    let found = stmt.query_map(args, |r| {
        Ok((
            r.get::<_, i64>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, i64>(4)?,
            r.get::<_, String>(5)?,
        ))
    })?;
    let mut out = Vec::new();
    for row in found {
        let (id, artist_id, release, parsed, reason, added) = row?;
        let Some(mut release) = read_release(&release) else {
            tracing::warn!(id, "a pending release whose release cannot be read is skipped");
            continue;
        };
        let parsed: serde_json::Value = serde_json::from_str(&parsed).unwrap_or_default();
        let reason = PendingReleaseReason::from_i64(reason);
        release.pending_release_reason = Some(reason);
        out.push(PendingAlbum {
            id,
            artist_id,
            album_ids: parsed["albumIds"]
                .as_array()
                .map(|a| a.iter().filter_map(|v| v.as_i64()).collect())
                .unwrap_or_default(),
            release,
            reason,
            added: parse_date(&added).unwrap_or_default(),
        });
    }
    Ok(out)
}

/// The pending releases of an artist.
pub fn pending_of_artist(conn: &Connection, artist_id: i64) -> anyhow::Result<Vec<PendingAlbum>> {
    rows(conn, "WHERE artist_id = ?1", [artist_id])
}

/// `GetPending`: the releases an RSS sync decides on again.
pub fn get_pending(conn: &Connection) -> anyhow::Result<Vec<ReleaseInfo>> {
    Ok(rows(conn, "", [])?.into_iter().map(|p| p.release).collect())
}

/// `MatchingReleasePredicate`: the same release from the same indexer.
fn matching(p: &PendingAlbum, release: &ReleaseInfo) -> bool {
    p.release.title == release.title
        && p.release.publish_date == release.publish_date
        && p.release.indexer == release.indexer
}

fn delete(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM pending_releases WHERE id = ?1", [id])?;
    Ok(())
}

/// `AddMany`: each release kept, unless the same one is pending for one of
/// its albums. Then only the reason may change: a release once held back
/// for want of a client keeps that reason.
pub fn add_many(
    conn: &Connection,
    now: DateTime<Utc>,
    items: &[(MusicDecision, PendingReleaseReason)],
) -> anyhow::Result<bool> {
    let mut changed = false;
    for (decision, reason) in items {
        let remote = &decision.remote;
        let Some(artist) = &remote.artist else {
            continue;
        };
        let album_ids = remote.album_ids();
        let existing = pending_of_artist(conn, artist.id)?;
        let mut same = existing
            .iter()
            .filter(|p| p.album_ids.iter().any(|id| album_ids.contains(id)) && matching(p, &remote.release));
        if let Some(first) = same.next() {
            if first.reason != *reason && first.reason != PendingReleaseReason::DownloadClientUnavailable {
                conn.execute(
                    "UPDATE pending_releases SET reason = ?2 WHERE id = ?1",
                    rusqlite::params![first.id, reason.as_i64()],
                )?;
                changed = true;
            }
            for duplicate in same {
                delete(conn, duplicate.id)?;
                changed = true;
            }
            continue;
        }
        let id = crate::store::sequence::next_id(conn, "pending_releases")?;
        conn.execute(
            "INSERT INTO pending_releases (id, artist_id, title, added, release, parsed_album_info, reason)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            rusqlite::params![
                id,
                artist.id,
                remote.release.title,
                crate::time::format_utc_precise(now),
                serde_json::to_string(&remote.release)?,
                json!({
                    "albumIds": album_ids,
                    "albumTitle": remote.parsed.as_ref().map(|p| p.album_title.clone()),
                    "artistName": remote.parsed.as_ref().map(|p| p.artist_name.clone()),
                })
                .to_string(),
                reason.as_i64(),
            ],
        )?;
        changed = true;
    }
    Ok(changed)
}

/// `Handle(AlbumGrabbedEvent)`: what was pending for the grabbed albums at
/// the grabbed quality or below goes. A better release stays, for the next
/// round to decide on.
pub fn remove_grabbed(conn: &Connection, remote: &RemoteAlbum) -> anyhow::Result<bool> {
    let Some(artist) = &remote.artist else {
        return Ok(false);
    };
    let ids = remote.album_ids();
    let mut existing = pending_of_artist(conn, artist.id)?;
    existing.retain(|p| p.album_ids.iter().any(|id| ids.contains(id)));
    if existing.is_empty() {
        return Ok(false);
    }
    let profiles = crate::store::catalog::list_quality_profiles(conn)?;
    let profile = profiles.iter().find(|p| p.id == artist.quality_profile_id);
    let grabbed = remote.quality();
    let mut changed = false;
    for p in existing {
        let quality = crate::music::parser::parse_album_title(&p.release.title)
            .map(|i| i.quality.quality)
            .unwrap_or(crate::model::QualityModel {
                version: 1,
                ..Default::default()
            });
        let compare = match profile {
            Some(profile) => crate::decision::upgradable::compare_model(profile, &grabbed, &quality),
            None => std::cmp::Ordering::Equal,
        };
        if compare != std::cmp::Ordering::Less {
            delete(conn, p.id)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// `Handle(RssSyncCompleteEvent)`: what the sync rejected goes.
pub fn remove_rejected(conn: &Connection, rejected: &[MusicDecision]) -> anyhow::Result<bool> {
    let pending = rows(conn, "", [])?;
    let mut changed = false;
    for d in rejected {
        for p in pending.iter().filter(|p| matching(p, &d.remote.release)) {
            delete(conn, p.id)?;
            changed = true;
        }
    }
    Ok(changed)
}

/// `GetQueueId`.
pub fn queue_id(pending_id: i64, album_id: Option<i64>) -> i64 {
    crate::downloads::queue::hash_int31(&format!("pending-{}-album{}", pending_id, album_id.unwrap_or(0)))
}

/// A pending release with what `IncludeRemoteAlbums` maps it to: its
/// artist, the albums it was kept for, the title parsed again for its
/// quality.
fn with_remote(conn: &Connection, p: PendingAlbum) -> anyhow::Result<Option<(PendingAlbum, RemoteAlbum)>> {
    // An artist removed but not yet cleaned up is skipped.
    let Some(artist) = crate::music::store::get_artist(conn, p.artist_id)? else {
        return Ok(None);
    };
    let albums = crate::music::decision::library_albums(
        conn,
        crate::music::store::albums_by_ids(conn, &p.album_ids)?,
    )?;
    let mut remote = RemoteAlbum::new(p.release.clone());
    remote.artist = Some(std::sync::Arc::new(artist));
    remote.albums = albums.into();
    remote.parsed = crate::music::parser::parse_album_title(&p.release.title);
    Ok(Some((p, remote)))
}

/// `GetQueueItem`: when it will be grabbed (its publication plus the
/// delay, at the next RSS sync at the earliest, else an interval after),
/// and the client its indexer names.
fn queue_item(
    conn: &Connection,
    catalog: &crate::music::decision::MusicCatalog,
    p: &PendingAlbum,
    remote: &std::sync::Arc<RemoteAlbum>,
    album_id: Option<i64>,
    next_rss_sync: Option<DateTime<Utc>>,
    now: DateTime<Utc>,
) -> anyhow::Result<super::queue::AlbumQueueItem> {
    use chrono::Duration;
    let far = DateTime::<Utc>::MAX_UTC;
    let tags = remote.artist.as_ref().map(|a| a.tags.clone()).unwrap_or_default();
    // `GetDelay`: the protocol's delay or the minimum age, the larger.
    let delay = catalog
        .delay_profile_for(&tags)
        .delay(p.release.protocol)
        .max(catalog.base.config.indexer.minimum_age);
    let delay = Duration::try_minutes(delay).unwrap_or(Duration::MAX);
    let mut ect = p.release.publish_date.checked_add_signed(delay).unwrap_or(far);
    match next_rss_sync {
        Some(next) if ect < next => ect = next,
        _ => {
            let interval =
                Duration::try_minutes(catalog.base.config.indexer.rss_sync_interval).unwrap_or(Duration::MAX);
            ect = ect.checked_add_signed(interval).unwrap_or(far);
        }
    }
    let mut download_client = None;
    if p.release.indexer_id > 0 {
        let indexer = crate::store::providers::get_provider(
            conn,
            crate::model::ProviderKind::Indexer,
            p.release.indexer_id,
        )?
        .as_ref()
        .and_then(crate::indexers::IndexerDefinition::from_provider);
        if let Some(i) = indexer.filter(|i| i.download_client_id > 0) {
            download_client = crate::store::providers::get_provider(
                conn,
                crate::model::ProviderKind::DownloadClient,
                i.download_client_id,
            )?
            .map(|c| c.name);
        }
    }
    Ok(super::queue::AlbumQueueItem {
        id: queue_id(p.id, album_id),
        artist_id: remote.artist.as_ref().map(|a| a.id),
        album_id,
        quality: remote.quality(),
        size: p.release.size,
        title: p.release.title.clone(),
        size_left: p.release.size,
        time_left: Some((ect - now).max(Duration::zero())),
        estimated_completion_time: Some(ect),
        added: Some(p.added),
        status: p.reason.queue_status(),
        tracked_download_status: None,
        tracked_download_state: None,
        status_messages: Vec::new(),
        error_message: album_id
            .is_none()
            .then(|| "Unable to find matching album(s)".to_string()),
        download_id: None,
        remote: Some(remote.clone()),
        protocol: p.release.protocol,
        download_client,
        download_client_has_post_import_category: false,
        indexer: Some(p.release.indexer.clone()).filter(|i| !i.is_empty()),
        output_path: None,
        download_forced: false,
    })
}

/// `GetPendingQueue`: one item per album of each pending release that is
/// not a fallback, the best (quality, then the preferred protocol) kept
/// for each album; a release that maps to no album is left out, as the
/// original's `Where(q => q.Album != null)` leaves it.
pub fn pending_queue(
    conn: &Connection,
    now: DateTime<Utc>,
) -> anyhow::Result<Vec<super::queue::AlbumQueueItem>> {
    let rows = rows(
        conn,
        "WHERE reason != ?1",
        [PendingReleaseReason::Fallback.as_i64()],
    )?;
    if rows.is_empty() {
        return Ok(Vec::new());
    }
    let catalog = crate::music::decision::MusicCatalog::load(conn, now)?;
    let next =
        crate::commands::scheduler::next_execution(conn, crate::commands::CommandBody::RssSync.type_name())?;
    let mut by_album: Vec<(i64, Vec<super::queue::AlbumQueueItem>)> = Vec::new();
    for p in rows {
        let Some((p, remote)) = with_remote(conn, p)? else {
            continue;
        };
        let remote = std::sync::Arc::new(remote);
        for album in remote.albums.iter() {
            let item = queue_item(conn, &catalog, &p, &remote, Some(album.album.id), next, now)?;
            match by_album.iter_mut().find(|(id, _)| *id == album.album.id) {
                Some((_, group)) => group.push(item),
                None => by_album.push((album.album.id, vec![item])),
            }
        }
    }
    let mut out = Vec::new();
    for (_, mut group) in by_album {
        let artist = group[0].remote.as_ref().and_then(|r| r.artist.clone());
        let profile = artist
            .as_ref()
            .and_then(|a| catalog.base.profile(a.quality_profile_id));
        let preferred = artist
            .as_ref()
            .map(|a| catalog.delay_profile_for(&a.tags))
            .and_then(|d| d.items.first().map(|i| i.protocol));
        group.sort_by(|a, b| {
            let by_quality = match profile {
                Some(p) => crate::decision::upgradable::compare_model(p, &b.quality, &a.quality),
                None => std::cmp::Ordering::Equal,
            };
            by_quality.then_with(|| {
                let rank =
                    |q: &super::queue::AlbumQueueItem| if Some(q.protocol) == preferred { 0 } else { 1 };
                rank(a).cmp(&rank(b))
            })
        });
        out.push(group.remove(0));
    }
    Ok(out)
}

/// `RemovePendingQueueItems`: every pending release of the artist for the
/// same album title as the one the queue id names. False when the id
/// names no pending release.
pub fn remove_pending_queue_items(conn: &Connection, queue_id_: i64) -> anyhow::Result<bool> {
    let all = rows(conn, "", [])?;
    let mut target = None;
    for p in &all {
        if p.album_ids.iter().any(|a| queue_id(p.id, Some(*a)) == queue_id_) {
            target = Some(p.clone());
            break;
        }
    }
    let Some(target) = target else {
        return Ok(false);
    };
    let title =
        |p: &PendingAlbum| crate::music::parser::parse_album_title(&p.release.title).map(|i| i.album_title);
    let wanted = title(&target);
    for p in all.iter().filter(|p| p.artist_id == target.artist_id) {
        if title(p) == wanted {
            conn.execute("DELETE FROM pending_releases WHERE id = ?1", [p.id])?;
        }
    }
    Ok(true)
}

/// `BlocklistService.Block(remoteAlbum, message)`: a release blocklisted
/// before any download (a pending release removed with "blocklist").
pub fn block_release(
    conn: &Connection,
    remote: &RemoteAlbum,
    message: &str,
    now: DateTime<Utc>,
) -> anyhow::Result<()> {
    let Some(artist) = &remote.artist else {
        return Ok(());
    };
    let release = &remote.release;
    let quality = remote.quality();
    let id = crate::store::sequence::next_id(conn, "blocklist")?;
    conn.execute(
        "INSERT INTO blocklist (id, artist_id, album_ids, source_title, quality, date, published_date, size,
            protocol, indexer, message, torrent_info_hash, indexer_flags)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 0)",
        rusqlite::params![
            id,
            artist.id,
            serde_json::to_string(&remote.album_ids())?,
            release.title,
            json!({
                "quality": quality.quality_id,
                "revision": {"version": quality.version, "real": quality.real, "isRepack": quality.is_repack},
            })
            .to_string(),
            crate::time::format_utc_precise(now),
            crate::time::format_utc_precise(release.publish_date),
            release.size,
            crate::music::decision::protocol_name(release.protocol),
            release.indexer,
            message,
            release.info_hash.clone().filter(|h| !h.is_empty()),
        ],
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::music::decision::specs::vectors::{album, profile, remote};
    use PendingReleaseReason::{Delay, DownloadClientUnavailable, Fallback};

    const MP3: &str = "Artist - Test Album (2020) MP3 320kbps";
    const FLAC: &str = "Artist - Test Album (2020) FLAC";

    fn now() -> DateTime<Utc> {
        "2026-12-25T10:00:00Z".parse().unwrap()
    }

    fn library() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::db::migrate(&mut conn, crate::Personality::Lidarr).unwrap();
        conn.execute_batch("PRAGMA foreign_keys = OFF").unwrap();
        crate::store::catalog::insert_quality_profile(&conn, &profile(&[], 6)).unwrap();
        conn
    }

    /// A release for `albums` from `indexer`, as a decision with no say on
    /// whether it was approved: that is the caller's.
    fn decision(title: &str, indexer: &str, albums: &[i64]) -> MusicDecision {
        let quality = crate::music::parser::parse_album_title(title)
            .unwrap()
            .quality
            .quality;
        let albums = albums.iter().map(|id| album(*id, None, 0)).collect();
        let mut remote = remote(title, albums, quality);
        remote.release.indexer = indexer.into();
        remote.release.publish_date = now();
        MusicDecision {
            remote,
            rejections: Vec::new(),
        }
    }

    fn pending(conn: &Connection) -> Vec<(String, String, PendingReleaseReason)> {
        rows(conn, "", [])
            .unwrap()
            .into_iter()
            .map(|p| (p.release.title, p.release.indexer, p.reason))
            .collect()
    }

    #[test]
    fn a_grab_leaves_a_better_pending_release() {
        let conn = library();
        let kept = [
            (decision(MP3, "One", &[1]), Delay),
            (decision(FLAC, "One", &[1]), Delay),
            (decision(MP3, "One", &[2]), Delay),
        ];
        add_many(&conn, now(), &kept).unwrap();
        assert!(remove_grabbed(&conn, &decision(MP3, "Two", &[1]).remote).unwrap());
        // The other album's stays as well.
        assert_eq!(
            pending(&conn),
            [
                (FLAC.into(), "One".into(), Delay),
                (MP3.into(), "One".into(), Delay)
            ]
        );
        assert!(remove_grabbed(&conn, &decision(FLAC, "Two", &[1]).remote).unwrap());
        assert_eq!(pending(&conn), [(MP3.into(), "One".into(), Delay)]);
    }

    #[test]
    fn a_rejected_release_takes_only_itself_out() {
        let conn = library();
        let kept = [
            (decision(MP3, "One", &[1]), Delay),
            (decision(MP3, "Two", &[1]), Delay),
        ];
        add_many(&conn, now(), &kept).unwrap();
        assert!(remove_rejected(&conn, &[decision(MP3, "One", &[1])]).unwrap());
        assert_eq!(pending(&conn), [(MP3.into(), "Two".into(), Delay)]);
        let mut newer = decision(MP3, "Two", &[1]);
        newer.remote.release.publish_date = now() + chrono::Duration::hours(1);
        assert!(!remove_rejected(&conn, &[newer]).unwrap());
    }

    #[test]
    fn a_release_that_waits_for_a_client_keeps_that_reason() {
        let conn = library();
        let add = |reason| {
            add_many(&conn, now(), &[(decision(MP3, "One", &[1]), reason)]).unwrap();
            pending(&conn)
        };
        assert_eq!(add(Delay), [(MP3.into(), "One".into(), Delay)]);
        assert_eq!(add(Fallback), [(MP3.into(), "One".into(), Fallback)]);
        let waiting = [(MP3.into(), "One".into(), DownloadClientUnavailable)];
        assert_eq!(add(DownloadClientUnavailable), waiting);
        assert_eq!(add(Delay), waiting);
    }
}
