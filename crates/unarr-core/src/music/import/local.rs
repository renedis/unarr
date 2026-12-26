//! `LocalTrack`, `ImportDecision<LocalTrack>` and `ImportResult` as
//! Lidarr's import passes them along: a file with its tags, what
//! identification matched it to, and the verdict of the specifications.

use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::mediafiles::local::ImportResultType;
use crate::model::QualityModel;
use crate::music::identification::model::{LocalTrack, ReleaseInfo, TrackInfo};
use crate::music::parser::ParsedAlbumInfo;
use crate::music::store::Artist;

/// `LocalTrack` with what the import adds to identification's.
#[derive(Debug, Clone, Default)]
pub struct MusicLocalTrack {
    pub local: LocalTrack,
    /// The tracks beyond `local.track` the user gave the file by hand.
    pub more_tracks: Vec<TrackInfo>,
    pub modified: Option<DateTime<Utc>>,
    pub folder_album_info: Option<ParsedAlbumInfo>,
    pub download_client_album_info: Option<ParsedAlbumInfo>,
    /// The library's artist of the album matched (or the override's).
    pub artist: Option<Arc<Artist>>,
    pub quality: QualityModel,
    pub release_group: Option<String>,
    pub scene_name: Option<String>,
    pub indexer_flags: i64,
}

impl MusicLocalTrack {
    pub fn path(&self) -> &str {
        &self.local.path
    }

    /// `Release`.
    pub fn release(&self) -> Option<&Arc<ReleaseInfo>> {
        self.local.release.as_ref()
    }

    /// `Album.Id`, 0 when nothing matched.
    pub fn album_id(&self) -> i64 {
        self.release().map_or(0, |r| r.album_id)
    }

    /// `Tracks`: the track the file was assigned to, when one was; more
    /// than one only from a manual import.
    pub fn tracks(&self) -> Vec<&TrackInfo> {
        self.local.track.iter().chain(&self.more_tracks).collect()
    }
}

/// `Rejection` with its `RejectionType`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrackRejection {
    pub reason: String,
    pub temporary: bool,
}

impl TrackRejection {
    pub fn permanent(reason: impl Into<String>) -> TrackRejection {
        TrackRejection {
            reason: reason.into(),
            temporary: false,
        }
    }
}

/// `ImportDecision<LocalTrack>`; `item` is `None` for a result about the
/// folder rather than a file.
#[derive(Debug, Clone)]
pub struct TrackDecision {
    pub item: Option<MusicLocalTrack>,
    pub rejections: Vec<TrackRejection>,
}

impl TrackDecision {
    pub fn new(item: MusicLocalTrack, rejections: Vec<TrackRejection>) -> TrackDecision {
        TrackDecision {
            item: Some(item),
            rejections,
        }
    }

    pub fn approved(&self) -> bool {
        self.rejections.is_empty()
    }
}

/// `ImportResult`.
#[derive(Debug, Clone)]
pub struct TrackImportResult {
    pub decision: TrackDecision,
    pub errors: Vec<String>,
}

impl TrackImportResult {
    pub fn new(decision: TrackDecision, errors: Vec<String>) -> TrackImportResult {
        TrackImportResult { decision, errors }
    }

    /// `ImportResult.Result`.
    pub fn result(&self) -> ImportResultType {
        if self.decision.approved() && !self.errors.is_empty() {
            ImportResultType::Skipped
        } else if !self.decision.approved() {
            ImportResultType::Rejected
        } else {
            ImportResultType::Imported
        }
    }

    /// A rejection about the folder, with no file.
    pub fn rejected(message: &str) -> TrackImportResult {
        TrackImportResult {
            decision: TrackDecision {
                item: None,
                rejections: vec![TrackRejection::permanent(message)],
            },
            errors: vec![message.to_string()],
        }
    }
}
