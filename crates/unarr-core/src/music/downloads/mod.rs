//! Album downloads from grab to queue, after Lidarr's `DownloadService`,
//! `TrackedDownloadService`, `DownloadMonitoringService`, `QueueService`,
//! `FailedDownloadService` and `IgnoredDownloadService`: what
//! `crate::downloads` is to Sonarr and `crate::movies::downloads` to
//! Radarr. The pieces with no media notion in them (the states, the
//! queue's ids and order, what a removal can ask for, how a grab can
//! fail) are the series side's. Completed downloads wait: their import is
//! `crate::music::import::completed`.

pub mod failed;
pub mod grab;
pub mod pending;
pub mod process;
pub mod queue;
pub mod tracked;

use crate::sync::Recover;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use chrono::{DateTime, Utc};

use crate::commands::CommandQueue;
use crate::db::Db;
use crate::downloadclients::{
    Client, DownloadClientDefinition, DownloadClientItem, DownloadClientService, DownloadItemStatus,
};
use crate::downloads::{GrabError, Grabbed, RemoveError, RemoveOptions, TrackedDownloadState};
use crate::music::decision::{QueuedAlbum, RemoteAlbum, StoreMusicLookup};

pub use failed::AlbumDownloadFailed;
pub use process::{process_decisions, ProcessedAlbums};
pub use queue::AlbumQueueItem;
pub use tracked::TrackedAlbumDownload;

/// Where a search reads the queue from.
pub type MusicQueueSource = Arc<dyn Fn() -> Vec<QueuedAlbum> + Send + Sync>;

/// Called with the albums whose release went to a client.
pub type GrabListener = Box<dyn Fn(Vec<i64>) + Send + Sync>;

pub struct MusicDownloads {
    db: Db,
    clients: DownloadClientService,
    /// `TrackedDownloadService`'s cache, by download id.
    tracked: Mutex<HashMap<String, TrackedAlbumDownload>>,
    /// `QueueService._queue`.
    queue: Mutex<Vec<AlbumQueueItem>>,
    dirty: AtomicBool,
    refresh_lock: tokio::sync::Mutex<()>,
    commands: OnceLock<Arc<CommandQueue>>,
    grab_listener: OnceLock<GrabListener>,
    notifier: OnceLock<Arc<crate::music::notifications::MusicNotifier>>,
}

impl MusicDownloads {
    pub fn new(db: Db, clients: DownloadClientService) -> MusicDownloads {
        MusicDownloads {
            db,
            clients,
            tracked: Mutex::new(HashMap::new()),
            queue: Mutex::new(Vec::new()),
            dirty: AtomicBool::new(true),
            refresh_lock: tokio::sync::Mutex::new(()),
            commands: OnceLock::new(),
            grab_listener: OnceLock::new(),
            notifier: OnceLock::new(),
        }
    }

    pub fn set_commands(&self, queue: Arc<CommandQueue>) {
        let _ = self.commands.set(queue);
    }

    pub fn commands(&self) -> Option<&Arc<CommandQueue>> {
        self.commands.get()
    }

    /// The notifications a grab is told to.
    pub fn set_notifier(&self, notifier: Arc<crate::music::notifications::MusicNotifier>) {
        let _ = self.notifier.set(notifier);
    }

    pub fn notifier(&self) -> Option<&Arc<crate::music::notifications::MusicNotifier>> {
        self.notifier.get()
    }

    pub fn set_grab_listener(&self, listener: GrabListener) {
        let _ = self.grab_listener.set(listener);
    }

    pub(crate) fn grabbed(&self, album_ids: Vec<i64>) {
        if let Some(listener) = self.grab_listener.get() {
            listener(album_ids);
        }
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    pub fn clients(&self) -> &DownloadClientService {
        &self.clients
    }

    pub fn mark_dirty(&self) {
        self.dirty.store(true, Ordering::SeqCst);
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty.load(Ordering::SeqCst)
    }

    /// `RefreshMonitoredDownloads`: every enabled client asked, every item
    /// tracked, failures processed, the queue rebuilt. Whether the queue
    /// changed.
    pub async fn refresh(&self, now: DateTime<Utc>) -> anyhow::Result<bool> {
        let _one_at_a_time = self.refresh_lock.lock().await;
        self.dirty.store(false, Ordering::SeqCst);
        let result = self.run_refresh(now).await;
        if result.is_err() {
            self.dirty.store(true, Ordering::SeqCst);
        }
        result
    }

    pub async fn refresh_if_dirty(&self, now: DateTime<Utc>) -> anyhow::Result<bool> {
        if !self.is_dirty() {
            return Ok(false);
        }
        self.refresh(now).await
    }

    async fn run_refresh(&self, now: DateTime<Utc>) -> anyhow::Result<bool> {
        let clients = self.clients();
        let definitions = clients.download_handling_enabled(true, now).await?;
        let context = clients.context(now).await?;
        let mut fetched: Vec<(DownloadClientDefinition, DownloadClientItem)> = Vec::new();
        let mut answered: Vec<i64> = Vec::new();
        for definition in definitions {
            let client = Client::new(&definition, &context);
            match client.items().await {
                Ok(items) => {
                    clients.record_success(definition.id).await;
                    answered.push(definition.id);
                    fetched.extend(items.into_iter().map(|i| (definition.clone(), i)));
                }
                Err(e) => {
                    clients.record_failure(definition.id, now).await;
                    tracing::warn!(client = %definition.name, error = %e.exception(), exception_type = e.exception_type(), "unable to retrieve queue and history items");
                }
            }
        }
        let existing = self.tracked_downloads();
        let (tracked_now, handle_completed) = self
            .db
            .call(move |conn| {
                let config = crate::store::config::MediaManagementConfig::load(conn)?;
                let lookup = StoreMusicLookup::new(conn);
                let mut out = Vec::new();
                for (definition, item) in fetched {
                    let previous = existing
                        .iter()
                        .find(|t| t.item.download_id == item.download_id)
                        .cloned();
                    let title = item.title.clone();
                    match tracked::track(conn, &lookup, &definition, item, previous) {
                        Ok(mut t) => {
                            if t.state == TrackedDownloadState::Downloading {
                                failed::check(conn, &mut t)?;
                            }
                            crate::music::import::completed::check(conn, &mut t)?;
                            out.push(t);
                        }
                        Err(e) => tracing::error!(title, error = %e, "couldn't process tracked download"),
                    }
                }
                Ok((out, config.enable_completed_download_handling))
            })
            .await?;
        let mut processed = Vec::with_capacity(tracked_now.len());
        for mut t in tracked_now {
            if t.state == TrackedDownloadState::FailedPending {
                if let Err(e) = failed::process_failed(self, &mut t, now).await {
                    tracing::error!(title = %t.item.title, error = %e, "failed to process the failed download");
                }
            }
            processed.push(t);
        }
        let before = self.queue();
        {
            let mut cache = self.tracked.lock().recover();
            let seen: Vec<String> = processed.iter().map(|t| t.item.download_id.clone()).collect();
            cache.retain(|id, t| seen.contains(id) || !answered.contains(&t.download_client));
            for t in cache.values_mut() {
                if !seen.contains(&t.item.download_id) {
                    t.is_trackable = false;
                }
            }
            for (order, mut t) in processed.into_iter().enumerate() {
                t.order = order;
                // `DownloadIsTrackable`: what is imported, failed or ignored
                // is left alone, and so is what is complete when completed
                // download handling is off.
                t.is_trackable = !matches!(
                    t.state,
                    TrackedDownloadState::Imported
                        | TrackedDownloadState::Failed
                        | TrackedDownloadState::Ignored
                ) && (handle_completed || t.item.status != DownloadItemStatus::Completed);
                cache.insert(t.item.download_id.clone(), t);
            }
        }
        self.rebuild_queue(now);
        Ok(self.queue() != before)
    }

    pub fn queue(&self) -> Vec<AlbumQueueItem> {
        self.queue.lock().recover().clone()
    }

    /// The queue for the decision engine's `QueueSpecification`.
    pub fn queued_albums(&self) -> Vec<QueuedAlbum> {
        queue::queued_albums(&self.queue.lock().recover())
    }

    pub fn queue_source(self: &Arc<Self>) -> MusicQueueSource {
        let downloads = self.clone();
        Arc::new(move || downloads.queued_albums())
    }

    pub fn find_queue_item(&self, id: i64) -> Option<AlbumQueueItem> {
        self.queue.lock().recover().iter().find(|q| q.id == id).cloned()
    }

    pub fn tracked(&self, download_id: &str) -> Option<TrackedAlbumDownload> {
        self.tracked.lock().recover().get(download_id).cloned()
    }

    pub fn tracked_downloads(&self) -> Vec<TrackedAlbumDownload> {
        self.tracked.lock().recover().values().cloned().collect()
    }

    pub fn stop_tracking(&self, download_ids: &[String], now: DateTime<Utc>) {
        {
            let mut tracked = self.tracked.lock().recover();
            for id in download_ids {
                tracked.remove(id);
            }
        }
        self.rebuild_queue(now);
    }

    /// A tracked download as its import left it.
    pub fn update_tracked(&self, mut t: TrackedAlbumDownload) {
        t.is_trackable = !matches!(
            t.state,
            TrackedDownloadState::Imported | TrackedDownloadState::Failed | TrackedDownloadState::Ignored
        );
        self.tracked
            .lock()
            .recover()
            .insert(t.item.download_id.clone(), t);
    }

    /// The queue made again from the tracked downloads as they are now.
    pub fn rebuild_queue_now(&self, now: DateTime<Utc>) {
        self.rebuild_queue(now);
    }

    fn rebuild_queue(&self, now: DateTime<Utc>) {
        let items = {
            let tracked = self.tracked.lock().recover();
            let mut all: Vec<&TrackedAlbumDownload> = tracked.values().collect();
            all.sort_by_key(|t| (t.order, t.item.download_id.clone()));
            queue::build(&all, now)
        };
        *self.queue.lock().recover() = items;
    }

    /// `DownloadService.DownloadReport`.
    pub async fn download_report(
        &self,
        remote: &RemoteAlbum,
        download_client_id: Option<i64>,
        now: DateTime<Utc>,
    ) -> Result<Grabbed, GrabError> {
        grab::download_report(self, remote, download_client_id, now).await
    }

    /// `QueueController.RemoveAction` for a tracked download.
    pub async fn remove_queue_item(
        &self,
        id: i64,
        options: RemoveOptions,
        now: DateTime<Utc>,
    ) -> Result<Option<AlbumDownloadFailed>, RemoveError> {
        let item = self.find_queue_item(id).ok_or(RemoveError::NotFound)?;
        let download_id = item.download_id.as_deref().ok_or(RemoveError::NotFound)?;
        let tracked = self.tracked(download_id).ok_or(RemoveError::NotFound)?;
        let failed = self.remove_tracked(&tracked, options, now).await?;
        self.stop_tracking(std::slice::from_ref(&tracked.item.download_id), now);
        Ok(failed)
    }

    /// `QueueController.RemoveMany`: ids that name nothing are skipped.
    pub async fn remove_queue_items(
        &self,
        ids: &[i64],
        options: RemoveOptions,
        now: DateTime<Utc>,
    ) -> Result<Vec<AlbumDownloadFailed>, RemoveError> {
        let mut to_remove: Vec<TrackedAlbumDownload> = Vec::new();
        for id in ids {
            let Some(item) = self.find_queue_item(*id) else {
                continue;
            };
            if let Some(tracked) = item.download_id.as_deref().and_then(|d| self.tracked(d)) {
                if !to_remove
                    .iter()
                    .any(|t| t.item.download_id == tracked.item.download_id)
                {
                    to_remove.push(tracked);
                }
            }
        }
        let mut removed = Vec::new();
        let mut failures = Vec::new();
        let mut outcome = Ok(());
        for tracked in &to_remove {
            match self.remove_tracked(tracked, options, now).await {
                Ok(failed) => failures.extend(failed),
                Err(e) => {
                    outcome = Err(e);
                    break;
                }
            }
            removed.push(tracked.item.download_id.clone());
        }
        self.stop_tracking(&removed, now);
        outcome.map(|()| failures)
    }

    async fn remove_tracked(
        &self,
        tracked: &TrackedAlbumDownload,
        options: RemoveOptions,
        now: DateTime<Utc>,
    ) -> Result<Option<AlbumDownloadFailed>, RemoveError> {
        if options.remove_from_client || options.change_category {
            let definition = self
                .clients
                .find(tracked.download_client)
                .await?
                .filter(|d| d.enable)
                .ok_or(RemoveError::ClientGone)?;
            let context = self.clients.context(now).await?;
            let client = Client::new(&definition, &context);
            if options.remove_from_client {
                client
                    .remove(&tracked.item, true)
                    .await
                    .map_err(|e| RemoveError::Other(e.into_anyhow()))?;
            } else if let Err(e) = client.mark_imported(&tracked.item).await {
                tracing::warn!(error = %e.exception(), exception_type = e.exception_type(), "failed to change the category of the download");
            }
        }
        let mut failed = None;
        if options.blocklist {
            // `DownloadItem.Removed`: what the client already dropped is
            // not removed again by the failure's handler.
            let mut tracked = tracked.clone();
            tracked.item.removed |= options.remove_from_client;
            failed = failed::mark_as_failed(self, &tracked, options.skip_redownload, now).await?;
        }
        if !options.remove_from_client && !options.blocklist && !options.change_category {
            failed::ignore_download(self, tracked, now).await?;
        }
        Ok(failed)
    }
}
