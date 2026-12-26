//! Lidarr's `ImportDecisionMaker`: each file's tags read and augmented,
//! the files identified as releases, and each release, then each of its
//! files, run through the import specifications
//! (`TrackImport/Specifications`), in the order of their source files.

use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use super::library::{DbLibrary, NoRemote, ServerAlbums};
use super::local::{MusicLocalTrack, TrackDecision, TrackRejection};
use crate::db::Db;
use crate::decision::upgradable::{compare_model, compare_revision};
use crate::downloadclients::DownloadClientItem;
use crate::model::{QualityModel, QualityProfile};
use crate::music::decision::{history_event, quality_of};
use crate::music::fingerprint::{AcoustIdClient, AllowFingerprinting, Fpcalc};
use crate::music::identification::candidates::{Overrides, RemoteAlbums};
use crate::music::identification::filename::FilenameInfo;
use crate::music::identification::model::{LocalAlbumRelease, LocalTrack};
use crate::music::identification::service::{identify, Config, Fingerprints, NoFingerprints, Sources};
use crate::music::metadata::LidarrMetadata;
use crate::music::parser::{parse_album_title, ParsedAlbumInfo};
use crate::music::store::{self, Artist};
use crate::store::config::MediaManagementConfig;

/// `FilterFilesType`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum FilterFiles {
    #[default]
    None,
    Known,
    Matched,
}

/// `ImportDecisionMakerConfig`.
#[derive(Debug, Clone, Copy, Default)]
pub struct DecisionConfig {
    pub filter: FilterFiles,
    pub new_download: bool,
    pub single_release: bool,
    pub include_existing: bool,
    pub add_new_artists: bool,
    /// The filter the metadata server is asked under, when `filter` keeps
    /// more files: a group with none this one keeps is not asked about.
    pub server_filter: Option<FilterFiles>,
}

/// `IdentificationOverrides`, by the library's ids.
#[derive(Debug, Clone, Default)]
pub struct DecisionOverrides {
    pub artist_id: Option<i64>,
    pub album_id: Option<i64>,
    pub release_id: Option<i64>,
}

/// What the decisions read besides the files: the fingerprinting, the
/// settings, the clock.
#[derive(Clone)]
pub struct DecisionEnv {
    pub db: Db,
    pub acoustid: Option<AcoustIdClient>,
    pub fpcalc: Option<Fpcalc>,
    pub allow_fingerprinting: AllowFingerprinting,
    /// The metadata server, asked only by a scan that adds artists.
    pub metadata: Option<LidarrMetadata>,
    pub config: MediaManagementConfig,
    /// Tag writing's settings (`WriteAudioTags`, scrubbing, covers).
    pub tags: crate::music::import::retag::TagSettings,
    pub now: DateTime<Utc>,
    /// `IRootFolderWatchingService.ReportFileSystemChangeBeginning`: what
    /// the import and the rename change in the library, told before.
    pub changes: crate::music::watch::ChangeReporter,
}

/// `MediaFileExtensions.Extensions`.
pub const EXTENSIONS: &[&str] = &[
    ".mp2", ".mp3", ".m4a", ".m4b", ".m4p", ".ogg", ".oga", ".opus", ".wma", ".wav", ".wv", ".flac", ".ape",
    ".aif", ".aiff", ".aifc",
];

pub fn is_audio_file(path: &str) -> bool {
    let ext = crate::mediafiles::extension(path).to_ascii_lowercase();
    EXTENSIONS.contains(&ext.as_str())
}

/// `DiskScanService.GetAudioFiles(path, allDirectories)`, sorted as the
/// disk lists them by name.
pub fn audio_files(path: &Path, all_directories: bool) -> Vec<String> {
    let files: Vec<std::path::PathBuf> = if all_directories {
        crate::mediafiles::transfer::files_under(path)
    } else {
        std::fs::read_dir(path)
            .map(|d| {
                d.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| p.is_file())
                    .collect()
            })
            .unwrap_or_default()
    };
    let mut out: Vec<String> = files
        .into_iter()
        .map(|p| p.to_string_lossy().into_owned())
        .filter(|p| is_audio_file(p))
        .collect();
    out.sort();
    out
}

static EXCLUDED_SUBFOLDERS: std::sync::LazyLock<fancy_regex::Regex> = std::sync::LazyLock::new(|| {
    fancy_regex::Regex::new(
        r"(?i)(?:\\|/|^)(?:extras|@eadir|\.@__thumb|extrafanart|plex versions|\.[^\\/]+)(?:\\|/)",
    )
    .expect("a valid regex")
});
static EXCLUDED_FILES: std::sync::LazyLock<fancy_regex::Regex> = std::sync::LazyLock::new(|| {
    fancy_regex::Regex::new(r"(?i)^\._|^Thumbs\.db$|^\.DS_store$|\.partial~$").expect("a valid regex")
});

/// `DiskScanService.FilterFiles`.
pub fn filter_files(base: &str, files: Vec<String>) -> Vec<String> {
    files
        .into_iter()
        .filter(|f| {
            let relative = crate::mediafiles::relative_path(base, f);
            !EXCLUDED_SUBFOLDERS.is_match(relative).unwrap_or(false)
                && !EXCLUDED_FILES
                    .is_match(crate::mediafiles::file_name(f))
                    .unwrap_or(false)
        })
        .collect()
}

/// `FingerprintingService.Lookup` over `fpcalc` and AcoustID, from a
/// blocking worker.
struct AcoustIdFingerprints {
    fpcalc: Fpcalc,
    client: AcoustIdClient,
    handle: tokio::runtime::Handle,
}

impl Fingerprints for AcoustIdFingerprints {
    fn lookup(&self, tracks: &mut [LocalTrack], threshold: f64) {
        let todo: Vec<usize> = (0..tracks.len())
            .filter(|i| tracks[*i].acoust_id_results.is_none())
            .collect();
        if todo.is_empty() {
            return;
        }
        let prints: Vec<_> = todo
            .iter()
            .map(|i| self.fpcalc.fingerprint(Path::new(&tracks[*i].path)))
            .collect();
        let results = self.handle.block_on(self.client.lookup(&prints, threshold));
        for (i, r) in todo.into_iter().zip(results) {
            tracks[i].acoust_id_results = r;
        }
    }
}

/// `MediaFileService.FilterUnchangedFiles`.
fn filter_unchanged(db: &Db, files: Vec<String>, filter: FilterFiles) -> Vec<String> {
    if filter == FilterFiles::None {
        return files;
    }
    let paths = files.clone();
    let known: Vec<(String, i64, String, bool)> = db
        .call_blocking(move |conn| {
            let mut out = Vec::new();
            let mut stmt = conn.prepare_cached(
                "SELECT f.path, f.size, f.modified, EXISTS (SELECT 1 FROM tracks t WHERE t.track_file_id = f.id)
                   FROM track_files f WHERE f.path = ?1",
            )?;
            for p in &paths {
                let rows = stmt.query_map([p], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?;
                for r in rows {
                    out.push(r?);
                }
            }
            Ok(out)
        })
        .unwrap_or_default();
    files
        .into_iter()
        .filter(|f| {
            let Some((_, size, modified, matched)) = known.iter().find(|(p, ..)| p == f) else {
                return true;
            };
            if filter == FilterFiles::Matched && !matched {
                return true;
            }
            let meta = std::fs::metadata(f).ok();
            let disk_size = meta.as_ref().map_or(0, |m| m.len() as i64);
            let disk_modified = meta.and_then(|m| m.modified().ok()).map(DateTime::<Utc>::from);
            let stored = crate::music::decision::parse_date(modified);
            let same_time = match (disk_modified, stored) {
                (Some(a), Some(b)) => (a - b).num_milliseconds().abs() <= 1000,
                _ => false,
            };
            !(disk_size == *size && same_time)
        })
        .collect()
}

/// `GetLocalTracks`: the tags of each file, read and augmented.
pub fn local_tracks(
    env: &DecisionEnv,
    files: Vec<String>,
    download_client_title: Option<&str>,
    folder_info: Option<&ParsedAlbumInfo>,
    filter: FilterFiles,
) -> (Vec<MusicLocalTrack>, Vec<TrackDecision>) {
    let count = files.len();
    let files = filter_unchanged(&env.db, files, filter);
    tracing::debug!("Analyzing {}/{count} files.", files.len());
    let download_client_info = download_client_title.and_then(parse_album_title);
    let mut tracks = Vec::with_capacity(files.len());
    for (i, path) in files.into_iter().enumerate() {
        tracing::debug!("Reading file {}/{count}", i + 1);
        let meta = std::fs::metadata(&path).ok();
        let file_track_info = crate::music::tags::read_tags(Path::new(&path));
        let mut t = MusicLocalTrack {
            local: LocalTrack {
                path: path.clone(),
                size: meta.as_ref().map_or(0, |m| m.len() as i64),
                file_track_info,
                ..Default::default()
            },
            modified: meta.and_then(|m| m.modified().ok()).map(DateTime::<Utc>::from),
            folder_album_info: folder_info.cloned(),
            download_client_album_info: download_client_info.clone(),
            ..Default::default()
        };
        augment(&mut t);
        tracks.push(t);
    }
    (tracks, Vec::new())
}

/// `AggregateQuality` and `AggregateReleaseGroup`.
fn augment(t: &mut MusicLocalTrack) {
    // The tags always give a quality (`Unknown` at worst).
    t.quality = t.local.file_track_info.quality.quality;
    let blank = |s: &Option<String>| s.as_deref().is_none_or(|s| s.trim().is_empty());
    let mut group = t
        .download_client_album_info
        .as_ref()
        .and_then(|i| i.release_group.clone());
    if blank(&group) {
        group = t.folder_album_info.as_ref().and_then(|i| i.release_group.clone());
    }
    if blank(&group) {
        group = t.local.file_track_info.release_group.clone();
    }
    t.release_group = group;
}

/// The library's artist whose metadata an album is credited to.
fn artist_of_metadata(db: &Db, metadata_id: i64) -> Option<Arc<Artist>> {
    db.call_blocking(move |conn| {
        let id: Option<i64> = conn
            .query_row(
                "SELECT id FROM artists WHERE artist_metadata_id = ?1",
                [metadata_id],
                |r| r.get(0),
            )
            .ok();
        Ok(match id {
            Some(id) => store::get_artist(conn, id)?,
            None => None,
        })
    })
    .ok()
    .flatten()
    .map(Arc::new)
}

/// `GetImportDecisions`.
pub fn import_decisions(
    env: &DecisionEnv,
    files: Vec<String>,
    overrides: &DecisionOverrides,
    download_client_item: Option<&DownloadClientItem>,
    folder_info: Option<&ParsedAlbumInfo>,
    config: &DecisionConfig,
) -> Vec<TrackDecision> {
    let (mut tracks, mut decisions) = local_tracks(
        env,
        files,
        download_client_item.map(|i| i.title.as_str()),
        folder_info,
        config.filter,
    );
    for t in &mut tracks {
        t.local.existing_file = !config.new_download;
    }
    let library = DbLibrary::new(env.db.clone());
    let id_overrides = Overrides {
        artist: overrides.artist_id.and_then(|id| {
            let artist = env
                .db
                .call_blocking(move |conn| store::get_artist(conn, id))
                .ok()
                .flatten()?;
            Some(library.artist_metadata(artist.metadata.id))
        }),
        album: overrides.album_id.and_then(|id| library.album(id)),
        release: overrides.release_id.and_then(|id| library.release(id)),
    };
    let fingerprints: Box<dyn Fingerprints> =
        match (&env.fpcalc, &env.acoustid, tokio::runtime::Handle::try_current()) {
            (Some(fpcalc), Some(client), Ok(handle)) => Box::new(AcoustIdFingerprints {
                fpcalc: fpcalc.clone(),
                client: client.clone(),
                handle,
            }),
            _ => Box::new(NoFingerprints),
        };
    let remote: Box<dyn RemoteAlbums + '_> = match (&env.metadata, tokio::runtime::Handle::try_current()) {
        (Some(metadata), Ok(handle)) if config.add_new_artists => {
            let only = config
                .server_filter
                .filter(|f| *f != config.filter)
                .map(|filter| {
                    let paths = tracks.iter().map(|t| t.local.path.clone()).collect();
                    filter_unchanged(&env.db, paths, filter).into_iter().collect()
                });
            Box::new(ServerAlbums::new(&library, metadata.clone(), handle, only))
        }
        _ => Box::new(NoRemote),
    };
    let read_tags = |p: &str| crate::music::tags::read_tags(Path::new(p));
    let sources = Sources {
        library: &library,
        remote: remote.as_ref(),
        fingerprints: fingerprints.as_ref(),
        augment: &FilenameInfo,
        read_tags: &read_tags,
    };
    let id_config = Config {
        new_download: config.new_download,
        single_release: config.single_release,
        include_existing: config.include_existing,
        add_new_artists: config.add_new_artists,
        allow_fingerprinting: env.allow_fingerprinting,
    };
    let originals = tracks;
    let plain: Vec<LocalTrack> = originals.iter().map(|t| t.local.clone()).collect();
    let releases = identify(&sources, plain, &id_overrides, &id_config);
    let override_artist = overrides
        .artist_id
        .and_then(|id| {
            env.db
                .call_blocking(move |conn| store::get_artist(conn, id))
                .ok()
                .flatten()
        })
        .map(Arc::new);
    // Grouped by album, in the order the albums are first met.
    let mut albums: Vec<(Option<String>, Vec<LocalAlbumRelease>)> = Vec::new();
    for r in releases {
        let key = r.album_release.as_ref().map(|a| a.album.foreign_album_id.clone());
        match albums.iter_mut().find(|(k, _)| *k == key) {
            Some((_, list)) => list.push(r),
            None => albums.push((key, vec![r])),
        }
    }
    let ctx = SpecContext::new(env);
    for (_, releases) in albums {
        let mut album_decisions: Vec<(Vec<MusicLocalTrack>, Vec<TrackRejection>, usize)> = Vec::new();
        for release in &releases {
            let artist = release
                .album_release
                .as_ref()
                .and_then(|r| artist_of_metadata(&env.db, r.album.artist.id))
                .or_else(|| override_artist.clone());
            let items: Vec<MusicLocalTrack> = release
                .local_tracks
                .iter()
                .map(|lt| {
                    // A library file a candidate brought along was read
                    // and augmented by identification (`ToLocalTrack`).
                    let mut item = match originals.iter().find(|o| o.local.path == lt.path) {
                        Some(o) => o.clone(),
                        None => {
                            let mut t = MusicLocalTrack {
                                local: lt.clone(),
                                modified: std::fs::metadata(&lt.path)
                                    .and_then(|m| m.modified())
                                    .ok()
                                    .map(DateTime::<Utc>::from),
                                ..Default::default()
                            };
                            augment(&mut t);
                            t
                        }
                    };
                    item.local = lt.clone();
                    item.artist = artist.clone();
                    item
                })
                .collect();
            let rejections = match &release.album_release {
                None => vec![TrackRejection::permanent(format!(
                    "Couldn't find similar album for {}",
                    describe_release(release)
                ))],
                Some(_) => {
                    album_specifications(&ctx, release, artist.as_deref(), config, download_client_item)
                }
            };
            if rejections.is_empty() {
                tracing::debug!("Album accepted");
            } else {
                tracing::debug!(
                    "Album rejected for the following reasons: {}",
                    rejections
                        .iter()
                        .map(|r| r.reason.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                );
            }
            album_decisions.push((items, rejections, release.track_count()));
        }
        // If several releases of the album are accepted, all but the one
        // with the most tracks are rejected (`OrderByDescending` is stable).
        let mut accepted: Vec<usize> = (0..album_decisions.len())
            .filter(|i| album_decisions[*i].1.is_empty())
            .collect();
        accepted.sort_by_key(|i| std::cmp::Reverse(album_decisions[*i].2));
        for i in accepted.into_iter().skip(1) {
            album_decisions[i].1.push(TrackRejection::permanent(
                "Multiple versions of an album not supported",
            ));
        }
        for (items, rejections, _) in album_decisions {
            // The files this identification gave a track.
            let mapped: Vec<String> = items
                .iter()
                .filter(|i| i.local.track.is_some())
                .map(|i| i.local.path.clone())
                .collect();
            for item in items {
                if rejections.is_empty() {
                    decisions.push(track_decision(&ctx, item, &mapped, download_client_item));
                } else {
                    decisions.push(TrackDecision::new(item, rejections.clone()));
                }
            }
        }
    }
    decisions
}

/// `LocalAlbumRelease.ToString()`: the files' common folder, or the file.
fn describe_release(release: &LocalAlbumRelease) -> String {
    let paths: Vec<String> = release.local_tracks.iter().map(|t| t.path.clone()).collect();
    match paths.as_slice() {
        [] => "[]".to_string(),
        [one] => one.clone(),
        _ => format!("[{}]", crate::mediafiles::longest_common_path(&paths)),
    }
}

/// `GetDecision(LocalTrack)`.
fn track_decision(
    ctx: &SpecContext<'_>,
    item: MusicLocalTrack,
    mapped: &[String],
    download_client_item: Option<&DownloadClientItem>,
) -> TrackDecision {
    if item.local.track.is_none() {
        let reason = if item.local.release.is_some() {
            format!("Couldn't parse track from: {}", track_info_text(&item))
        } else {
            format!("Couldn't parse album from: {}", track_info_text(&item))
        };
        return TrackDecision::new(item, vec![TrackRejection::permanent(reason)]);
    }
    let rejections = track_specifications(ctx, &item, mapped, download_client_item);
    if rejections.is_empty() {
        tracing::debug!("File accepted");
    } else {
        tracing::debug!(
            "File rejected for the following reasons: {}",
            rejections
                .iter()
                .map(|r| r.reason.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        );
    }
    TrackDecision::new(item, rejections)
}

/// `ParsedTrackInfo.ToString()`.
fn track_info_text(item: &MusicLocalTrack) -> String {
    let info = &item.local.file_track_info;
    let numbers: Vec<String> = info.track_numbers.iter().map(|n| n.to_string()).collect();
    format!(
        "[{}] {} - {} - {}",
        info.release_group.clone().unwrap_or_default(),
        info.artist_title.clone().unwrap_or_default(),
        numbers.join("-"),
        info.title.clone().unwrap_or_default()
    )
}

/// What the specifications read of the library and the settings.
pub struct SpecContext<'e> {
    env: &'e DecisionEnv,
    profiles: Vec<QualityProfile>,
    root_folders: Vec<String>,
    /// `DownloadPropersAndRepacks` is not `DoNotPrefer`.
    propers_preferred: bool,
}

impl<'e> SpecContext<'e> {
    pub fn new(env: &'e DecisionEnv) -> SpecContext<'e> {
        let (profiles, root_folders, propers) = env
            .db
            .call_blocking(|conn| {
                let profiles = crate::store::catalog::list_quality_profiles(conn)?;
                let mut stmt = conn.prepare("SELECT path FROM root_folders ORDER BY id")?;
                let roots = stmt
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                let propers = crate::store::config::config(conn, "downloadpropersandrepacks")?;
                Ok((profiles, roots, propers))
            })
            .unwrap_or_default();
        SpecContext {
            env,
            profiles,
            root_folders,
            propers_preferred: propers.is_none_or(|p| !p.eq_ignore_ascii_case("DoNotPrefer")),
        }
    }

    fn profile(&self, artist: Option<&Artist>) -> Option<&QualityProfile> {
        let id = artist?.quality_profile_id;
        self.profiles.iter().find(|p| p.id == id)
    }

    /// `RootFolderService.GetBestRootFolder(path)`.
    fn best_root_folder(&self, path: &str) -> Option<&str> {
        self.root_folders
            .iter()
            .filter(|r| crate::mediafiles::is_parent_path(r, path) || crate::mediafiles::path_equals(r, path))
            .max_by_key(|r| r.len())
            .map(String::as_str)
    }
}

/// A track of a release and its file, if any.
struct ReleaseFile {
    track_id: i64,
    /// 0 for none.
    file_id: i64,
    quality: Option<QualityModel>,
    path: Option<String>,
    size: i64,
}

/// The files of a release's tracks, with their qualities, paths and sizes.
fn release_files(db: &Db, release_id: i64) -> Vec<ReleaseFile> {
    db.call_blocking(move |conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT t.id, t.track_file_id, f.quality, f.path, f.size FROM tracks t
               LEFT JOIN track_files f ON f.id = t.track_file_id
              WHERE t.album_release_id = ?1 ORDER BY t.id",
        )?;
        let rows = stmt.query_map([release_id], |r| {
            Ok(ReleaseFile {
                track_id: r.get(0)?,
                file_id: r.get(1)?,
                quality: r
                    .get::<_, Option<String>>(2)?
                    .and_then(|q| serde_json::from_str::<serde_json::Value>(&q).ok())
                    .map(|q| quality_of(&q)),
                path: r.get(3)?,
                size: r.get::<_, Option<i64>>(4)?.unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<Vec<_>, _>>()?)
    })
    .unwrap_or_default()
}

/// The monitored release of an album and whether any release will do.
fn album_release_state(db: &Db, album_id: i64) -> (Option<i64>, bool) {
    db.call_blocking(move |conn| {
        let monitored: Option<i64> = conn
            .query_row(
                "SELECT id FROM album_releases WHERE album_id = ?1 AND monitored = 1 ORDER BY id LIMIT 1",
                [album_id],
                |r| r.get(0),
            )
            .ok();
        let any: bool = conn
            .query_row(
                "SELECT any_release_ok FROM albums WHERE id = ?1",
                [album_id],
                |r| r.get(0),
            )
            .unwrap_or(false);
        Ok((monitored, any))
    })
    .unwrap_or_default()
}

/// .NET's `{0:P1}` and `{0:P0}` in the invariant culture.
fn percent(value: f64, decimals: usize) -> String {
    format!("{:.*} %", decimals, value * 100.0)
}

const ALBUM_THRESHOLD: f64 = 0.20;
const TRACK_THRESHOLD: f64 = 0.40;

/// The album specifications, in the order of their source files.
fn album_specifications(
    ctx: &SpecContext<'_>,
    item: &LocalAlbumRelease,
    artist: Option<&Artist>,
    config: &DecisionConfig,
    download_client_item: Option<&DownloadClientItem>,
) -> Vec<TrackRejection> {
    let release = item.album_release.as_ref().expect("checked by the caller");
    let db = &ctx.env.db;
    let (current_release, any_release_ok) = album_release_state(db, release.album_id);
    let current_files = current_release
        .map(|id| release_files(db, id))
        .unwrap_or_default();
    let qualities_of_tracks =
        |paths: &[crate::music::identification::model::LocalTrack]| -> Vec<QualityModel> {
            paths.iter().map(|t| t.file_track_info.quality.quality).collect()
        };
    let mut out = Vec::new();
    // AlbumUpgradeSpecification
    if let (Some(current), Some(profile)) = (current_release, ctx.profile(artist)) {
        if release.id != current {
            let mut new = qualities_of_tracks(&item.local_tracks);
            new.sort_by(|a, b| compare_model(profile, a, b));
            let mut existing: Vec<QualityModel> = current_files
                .iter()
                .filter(|f| f.file_id != 0)
                .filter_map(|f| f.quality)
                .collect();
            existing.sort_by(|a, b| compare_model(profile, a, b));
            if let (Some(new_min), Some(existing_min)) = (new.first(), existing.first()) {
                if compare_model(profile, existing_min, new_min) == std::cmp::Ordering::Greater {
                    out.push(TrackRejection::permanent(
                        "Not an upgrade for existing album file(s)",
                    ));
                }
            }
        }
    }
    // AlreadyImportedSpecification
    if let Some(dl) = download_client_item {
        let release_has_file = release_files(db, release.id).iter().any(|f| f.file_id != 0);
        if release_has_file {
            if let Some(rejection) = already_imported(db, release.album_id, &dl.download_id) {
                out.push(rejection);
            }
        }
    }
    // ArtistPathInRootFolderSpecification
    let path_to_check = match artist {
        Some(a) if !a.path.trim().is_empty() => a.path.clone(),
        _ => item
            .local_tracks
            .first()
            .and_then(|t| crate::mediafiles::parent_path(&t.path))
            .unwrap_or("")
            .to_string(),
    };
    if ctx.best_root_folder(&path_to_check).is_none() {
        out.push(TrackRejection::permanent(format!(
            "Destination folder {path_to_check} is not in a Root Folder"
        )));
    }
    // CloseAlbumMatchSpecification
    if config.new_download {
        let dist = item.distance.normalized_distance();
        if dist > ALBUM_THRESHOLD {
            out.push(TrackRejection::permanent(format!(
                "Album match is not close enough: {} vs {} {}",
                percent(1.0 - dist, 1),
                percent(1.0 - ALBUM_THRESHOLD, 0),
                item.distance.reasons()
            )));
        } else {
            let worst = item
                .local_tracks
                .iter()
                .filter_map(|t| t.distance.as_ref())
                .max_by(|a, b| a.normalized_distance().total_cmp(&b.normalized_distance()));
            match worst {
                None => out.push(TrackRejection::permanent("No tracks matched")),
                Some(d) if d.normalized_distance() > TRACK_THRESHOLD => {
                    out.push(TrackRejection::permanent(format!(
                        "Worst track match: {} vs {} {}",
                        percent(1.0 - d.normalized_distance(), 1),
                        percent(1.0 - TRACK_THRESHOLD, 0),
                        d.reasons()
                    )))
                }
                Some(_) => {}
            }
        }
    } else {
        let dist = item
            .distance
            .normalized_distance_excluding(&["missing_tracks", "unmatched_tracks"]);
        if dist > ALBUM_THRESHOLD {
            out.push(TrackRejection::permanent(format!(
                "Album match is not close enough: {} vs {} {}",
                percent(1.0 - dist, 1),
                percent(1.0 - ALBUM_THRESHOLD, 0),
                item.distance.reasons()
            )));
        }
    }
    // MoreTracksSpecification
    if let Some(current) = current_release {
        let existing = current_files.iter().filter(|f| f.file_id != 0).count();
        if release.id != current && item.track_count() < existing {
            out.push(TrackRejection::permanent(
                "Has fewer tracks than existing release",
            ));
        }
    }
    // NoMissingOrUnmatchedTracksSpecification
    if config.new_download && !item.track_mapping.local_extra.is_empty() {
        out.push(TrackRejection::permanent("Has unmatched tracks"));
    } else if config.new_download && !item.track_mapping.mb_extra.is_empty() {
        out.push(TrackRejection::permanent("Has missing tracks"));
    }
    // ReleaseWantedSpecification; `MapAlbum` lets any release of an album
    // the library does not have do.
    if !(release.monitored || any_release_ok || release.album_id == 0) {
        out.push(TrackRejection::permanent("Album release not requested"));
    }
    out
}

/// `AlreadyImportedSpecification`, past its first checks.
fn already_imported(db: &Db, album_id: i64, download_id: &str) -> Option<TrackRejection> {
    let download_id = download_id.to_string();
    let history: Vec<(i64, String)> = db
        .call_blocking(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT coalesce(event_type, 0), date FROM history WHERE album_id = ?1 AND download_id = ?2
                  ORDER BY date DESC, id DESC",
            )?;
            let rows = stmt.query_map(rusqlite::params![album_id, download_id], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })
        .unwrap_or_default();
    let date = |e: i64| {
        history
            .iter()
            .find(|(t, _)| *t == e)
            .and_then(|(_, d)| crate::music::decision::parse_date(d))
    };
    let imported = date(history_event::DOWNLOAD_IMPORTED)?;
    let reject = || {
        TrackRejection::permanent(format!(
            "Album already imported at {}",
            crate::mediafiles::specs::local_time(imported)
        ))
    };
    match date(history_event::GRABBED) {
        Some(grabbed) if grabbed > imported => None,
        Some(grabbed) if imported > grabbed => Some(reject()),
        Some(_) => None,
        None => Some(reject()),
    }
}

/// The track specifications, in the order of their source files.
fn track_specifications(
    ctx: &SpecContext<'_>,
    item: &MusicLocalTrack,
    mapped: &[String],
    _download_client_item: Option<&DownloadClientItem>,
) -> Vec<TrackRejection> {
    let config = &ctx.env.config;
    let mut out = Vec::new();
    // CloseTrackMatchSpecification
    if let Some(d) = &item.local.distance {
        let dist = d.normalized_distance();
        if dist > TRACK_THRESHOLD {
            out.push(TrackRejection::permanent(format!(
                "Track match is not close enough: {} vs {} {}",
                percent(1.0 - dist, 1),
                percent(1.0 - TRACK_THRESHOLD, 0),
                d.reasons()
            )));
        }
    }
    // FreeSpaceSpecification
    if !config.skip_free_space_check_when_importing && !item.local.existing_file {
        if let Some(parent) = item
            .artist
            .as_ref()
            .and_then(|a| crate::mediafiles::parent_path(&a.path).map(String::from))
        {
            if let Some(free) = crate::fs::free_space(Path::new(&parent)) {
                if free < item.local.size + config.minimum_free_space_when_importing_mb * 1024 * 1024 {
                    out.push(TrackRejection::permanent("Not enough free space"));
                }
            }
        }
    }
    // NotUnpackingSpecification
    if !item.local.existing_file {
        let mut parent = Path::new(item.path()).parent();
        'outer: while let Some(p) = parent {
            let name = p
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            for folder in config.download_client_working_folders.split('|') {
                if name.starts_with(folder) {
                    out.push(TrackRejection::permanent("File is still being unpacked"));
                    break 'outer;
                }
            }
            parent = p.parent();
        }
    }
    let tracks = item.tracks();
    let files: Vec<ReleaseFile> = tracks
        .first()
        .map(|t| release_files(&ctx.env.db, t.album_release_id))
        .unwrap_or_default();
    let with_files: Vec<&ReleaseFile> = files
        .iter()
        .filter(|f| f.file_id != 0 && tracks.iter().any(|t| t.id == f.track_id))
        .collect();
    // SameTracksImportSpecification: the file of these tracks holds no
    // track this file does not.
    for held in &with_files {
        let others = files
            .iter()
            .filter(|f| f.file_id == held.file_id && !tracks.iter().any(|t| t.id == f.track_id))
            .count();
        if others > 0 {
            out.push(TrackRejection::permanent(
                "Track file on disk contains more tracks than this file contains",
            ));
            break;
        }
    }
    // Not in Lidarr: a file of the library does not take a track whose
    // file is a copy of it (same size, another path) still on disk and
    // left without a track here. Lidarr lets the copy take the track, and
    // loses it once the copy is deleted (`docs/phase-6-lidarr.md`, "A copy
    // of a mapped file").
    if item.local.existing_file
        && with_files.iter().any(|f| {
            f.size == item.local.size
                && f.path.as_deref().is_some_and(|p| {
                    p != item.path() && !mapped.iter().any(|m| m == p) && Path::new(p).exists()
                })
        })
    {
        out.push(TrackRejection::permanent(
            "Track already has a copy of this file on disk",
        ));
    }
    // UpgradeSpecification
    if let Some(profile) = ctx.profile(item.artist.as_deref()) {
        for held in &with_files {
            let Some(existing) = &held.quality else { continue };
            let compare = crate::decision::upgradable::compare_quality(
                profile,
                item.quality.quality_id,
                existing.quality_id,
            );
            if compare == std::cmp::Ordering::Less {
                out.push(TrackRejection::permanent(format!(
                    "Not an upgrade for existing track file(s). New Quality is {}",
                    crate::music::quality::by_id(item.quality.quality_id).name
                )));
                break;
            }
            if compare == std::cmp::Ordering::Equal
                && ctx.propers_preferred
                && compare_revision(&item.quality, existing) == std::cmp::Ordering::Less
            {
                out.push(TrackRejection::permanent(
                    "Not an upgrade for existing track file(s)",
                ));
                break;
            }
        }
    }
    out
}
