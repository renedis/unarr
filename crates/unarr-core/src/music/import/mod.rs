//! Lidarr's import (`MediaFiles/TrackImport`, `DownloadedTracksImportService`,
//! `CompletedDownloadService`, `DiskScanService`): the files of a download
//! or a folder are read, identified (`crate::music::identification`),
//! judged by the import specifications, moved into the artist's folder
//! and recorded, with the history, the hub and the notifications told.
//!
//! The modules follow the original's classes: `local` holds `LocalTrack`
//! and the decision and result shapes, `library` what identification reads
//! of the database, `decide` the `ImportDecisionMaker` with the
//! specifications, `approve` `ImportApprovedTracks`, `missing` the artists
//! and albums it adds, `completed` the completed download handling,
//! `manual` the manual import, `scan` the disk scan, `rename` and `retag`
//! the two previews.

pub mod approve;
pub mod completed;
pub mod decide;
pub mod events;
pub mod filedate;
pub mod library;
pub mod local;
pub mod manual;
mod missing;
pub mod rename;
pub mod retag;
pub mod scan;
