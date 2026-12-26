//! The library identification reads, from the database: what
//! `ReleaseService`, `AlbumService`, `ArtistService` and `MediaFileService`
//! give `CandidateService` in the original. Releases are read with their
//! album and tracks when first asked for and kept for the import, as the
//! original's lazy loads keep them for its decisions. Identification runs
//! on a blocking worker, not on the database thread (it may wait on
//! AcoustID), and asks the database one query at a time.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use chrono::NaiveDate;
use rusqlite::{params_from_iter, Connection};
use serde_json::Value;

use crate::db::Db;
use crate::music::identification::candidates::{Library, LibraryArtist, RemoteAlbums};
use crate::music::identification::model::{
    AlbumInfo, ArtistRef, ExistingFile, LocalAlbumRelease, Medium, ReleaseInfo, TrackInfo,
};
use crate::music::metadata::{map_album, uuid_text, AlbumResource, LidarrMetadata, MetadataError};
use crate::music::parser::clean_artist_name;

/// `DateTime?` as the database keeps it, to the day.
pub fn date_of(text: Option<&str>) -> Option<NaiveDate> {
    let text = text?;
    NaiveDate::parse_from_str(text.get(..10)?, "%Y-%m-%d").ok()
}

fn strings(v: &str) -> Vec<String> {
    serde_json::from_str::<Vec<String>>(v).unwrap_or_default()
}

type ReleaseRow = (
    i64,
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    Option<String>,
    i64,
    bool,
);

type TrackRow = (
    i64,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    i64,
    i64,
    i64,
    i64,
);

type AlbumRow = (i64, String, String, Option<String>, String, Option<String>, i64);

/// The library of one import.
pub struct DbLibrary {
    db: Db,
    artists: RefCell<HashMap<i64, Arc<ArtistRef>>>,
    albums: RefCell<HashMap<i64, Arc<AlbumInfo>>>,
    releases: RefCell<HashMap<i64, Arc<ReleaseInfo>>>,
}

impl DbLibrary {
    pub fn new(db: Db) -> DbLibrary {
        DbLibrary {
            db,
            artists: RefCell::new(HashMap::new()),
            albums: RefCell::new(HashMap::new()),
            releases: RefCell::new(HashMap::new()),
        }
    }

    /// One query on the database thread; a failure reads as nothing, as
    /// the original's lazy loads would have thrown inside a decision.
    fn query<T, F>(&self, f: F) -> T
    where
        T: Send + Default + 'static,
        F: FnOnce(&Connection) -> rusqlite::Result<T> + Send + 'static,
    {
        self.db
            .call_blocking(move |conn| Ok(f(conn)?))
            .unwrap_or_else(|e| {
                tracing::warn!(error = %e, "identification could not read the library");
                T::default()
            })
    }

    /// The artist metadata of that id.
    pub fn artist_metadata(&self, id: i64) -> Arc<ArtistRef> {
        if let Some(a) = self.artists.borrow().get(&id) {
            return a.clone();
        }
        let found: Option<(String, String)> = self.query(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT foreign_artist_id, name FROM artist_metadata WHERE id = ?1")?;
            let mut rows = stmt.query_map([id], |r| Ok((r.get(0)?, r.get(1)?)))?;
            rows.next().transpose()
        });
        let (foreign_artist_id, name) = found.unwrap_or_default();
        let artist = Arc::new(ArtistRef {
            id,
            foreign_artist_id,
            name,
        });
        self.artists.borrow_mut().insert(id, artist.clone());
        artist
    }

    /// The album of that id.
    pub fn album(&self, id: i64) -> Option<Arc<AlbumInfo>> {
        if let Some(a) = self.albums.borrow().get(&id) {
            return Some(a.clone());
        }
        let row: Option<AlbumRow> = self.query(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, foreign_album_id, title, release_date, album_type, secondary_types, artist_metadata_id
                   FROM albums WHERE id = ?1",
            )?;
            let mut rows = stmt.query_map([id], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?))
            })?;
            rows.next().transpose()
        });
        let (id, foreign, title, release_date, album_type, secondary, metadata_id) = row?;
        let album = Arc::new(AlbumInfo {
            id,
            foreign_album_id: foreign,
            title,
            release_date: date_of(release_date.as_deref()),
            album_type,
            secondary_types: secondary.as_deref().map(strings).unwrap_or_default(),
            artist: self.artist_metadata(metadata_id),
        });
        self.albums.borrow_mut().insert(id, album.clone());
        Some(album)
    }

    /// `AlbumService.FindById(foreignAlbumId)`.
    pub fn album_id_by_foreign_id(&self, id: &str) -> Option<i64> {
        let id = id.to_string();
        self.query(move |conn| {
            let mut stmt = conn.prepare_cached("SELECT id FROM albums WHERE foreign_album_id = ?1")?;
            let mut rows = stmt.query_map([id], |r| r.get(0))?;
            rows.next().transpose()
        })
    }

    /// The release of that id, with its album and tracks.
    pub fn release(&self, id: i64) -> Option<Arc<ReleaseInfo>> {
        if let Some(r) = self.releases.borrow().get(&id) {
            return Some(r.clone());
        }
        self.load_releases("WHERE id = ?1", vec![Value::from(id)])
            .into_iter()
            .next()
    }

    fn load_releases(&self, filter: &str, args: Vec<Value>) -> Vec<Arc<ReleaseInfo>> {
        let sql = format!(
            "SELECT id, album_id, foreign_release_id, old_foreign_release_ids, title, status, label,
                    disambiguation, country, release_date, media, coalesce(track_count, 0), monitored
               FROM album_releases {filter}"
        );
        let rows: Vec<ReleaseRow> = self.query(move |conn| {
            let mut stmt = conn.prepare(&sql)?;
            let params: Vec<rusqlite::types::Value> = args.iter().map(sql_value).collect();
            let rows = stmt.query_map(params_from_iter(params), |r| {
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
                    r.get(9)?,
                    r.get(10)?,
                    r.get(11)?,
                    r.get(12)?,
                ))
            })?;
            rows.collect()
        });
        let mut out = Vec::with_capacity(rows.len());
        for (
            id,
            album_id,
            foreign,
            old,
            title,
            status,
            label,
            disambiguation,
            country,
            release_date,
            media,
            track_count,
            monitored,
        ) in rows
        {
            if let Some(r) = self.releases.borrow().get(&id) {
                out.push(r.clone());
                continue;
            }
            let Some(album) = self.album(album_id) else {
                continue;
            };
            let media: Vec<Medium> = media
                .as_deref()
                .and_then(|m| serde_json::from_str::<Vec<Value>>(m).ok())
                .unwrap_or_default()
                .iter()
                .map(|m| Medium {
                    number: m["number"].as_i64().unwrap_or(0) as i32,
                    name: m["name"].as_str().unwrap_or("").to_string(),
                    format: m["format"].as_str().unwrap_or("").to_string(),
                })
                .collect();
            let release = Arc::new(ReleaseInfo {
                id,
                album_id,
                foreign_release_id: foreign,
                old_foreign_release_ids: strings(&old),
                title,
                status,
                label: label.as_deref().map(strings).unwrap_or_default(),
                disambiguation: disambiguation.unwrap_or_default(),
                country: country.as_deref().map(strings).unwrap_or_default(),
                release_date: date_of(release_date.as_deref()),
                media,
                track_count: track_count as i32,
                monitored,
                tracks: self.tracks_of(id),
                album,
            });
            self.releases.borrow_mut().insert(id, release.clone());
            out.push(release);
        }
        out
    }

    fn tracks_of(&self, release_id: i64) -> Vec<TrackInfo> {
        let rows: Vec<TrackRow> = self.query(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, foreign_track_id, old_foreign_track_ids, foreign_recording_id, old_foreign_recording_ids,
                        title, track_number, absolute_track_number, duration, medium_number, artist_metadata_id
                   FROM tracks WHERE album_release_id = ?1 ORDER BY id",
            )?;
            let rows = stmt.query_map([release_id], |r| {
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
                    r.get(9)?,
                    r.get(10)?,
                ))
            })?;
            rows.collect()
        });
        rows.into_iter()
            .map(
                |(
                    id,
                    foreign,
                    old,
                    recording,
                    old_recording,
                    title,
                    number,
                    absolute,
                    duration,
                    medium,
                    artist,
                )| {
                    TrackInfo {
                        id,
                        album_release_id: release_id,
                        foreign_track_id: foreign,
                        old_foreign_track_ids: strings(&old),
                        foreign_recording_id: recording,
                        old_foreign_recording_ids: strings(&old_recording),
                        title: title.unwrap_or_default(),
                        track_number: number.unwrap_or_default(),
                        absolute_track_number: absolute as i32,
                        duration,
                        medium_number: medium as i32,
                        artist: self.artist_metadata(artist),
                    }
                },
            )
            .collect()
    }
}

fn sql_value(v: &Value) -> rusqlite::types::Value {
    match v {
        Value::Number(n) => rusqlite::types::Value::Integer(n.as_i64().unwrap_or(0)),
        Value::String(s) => rusqlite::types::Value::Text(s.clone()),
        _ => rusqlite::types::Value::Null,
    }
}

impl Library for DbLibrary {
    fn release_by_foreign_id(&self, id: &str) -> Option<Arc<ReleaseInfo>> {
        let found = self.load_releases("WHERE foreign_release_id = ?1", vec![Value::from(id)]);
        if let Some(r) = found.into_iter().next() {
            return Some(r);
        }
        let like = format!("%\"{id}\"%");
        self.load_releases(
            "WHERE old_foreign_release_ids LIKE ?1 ORDER BY id",
            vec![Value::from(like)],
        )
        .into_iter()
        .next()
    }

    fn releases_by_album(&self, album_id: i64) -> Vec<Arc<ReleaseInfo>> {
        self.load_releases("WHERE album_id = ?1 ORDER BY id", vec![Value::from(album_id)])
    }

    fn albums_of_artist(&self, artist_metadata_id: i64) -> Vec<Arc<AlbumInfo>> {
        let ids: Vec<i64> = self.query(move |conn| {
            let mut stmt =
                conn.prepare_cached("SELECT id FROM albums WHERE artist_metadata_id = ?1 ORDER BY id")?;
            let rows = stmt.query_map([artist_metadata_id], |r| r.get(0))?;
            rows.collect()
        });
        ids.into_iter().filter_map(|id| self.album(id)).collect()
    }

    fn artists(&self) -> Vec<LibraryArtist> {
        let rows: Vec<(i64, String, String, String, String)> = self.query(|conn| {
            let mut stmt = conn.prepare(
                "SELECT m.id, m.foreign_artist_id, m.name, a.clean_name, m.aliases
                   FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id ORDER BY a.id",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?;
            rows.collect()
        });
        rows.into_iter()
            .map(|(id, foreign, name, clean, aliases)| {
                let artist = Arc::new(ArtistRef {
                    id,
                    foreign_artist_id: foreign,
                    name: name.clone(),
                });
                self.artists.borrow_mut().insert(id, artist.clone());
                LibraryArtist {
                    artist,
                    clean_name: if clean.is_empty() {
                        clean_artist_name(&name)
                    } else {
                        clean
                    },
                    aliases: strings(&aliases),
                }
            })
            .collect()
    }

    fn artist_by_foreign_id(&self, id: &str) -> Option<Arc<ArtistRef>> {
        let id = id.to_string();
        let metadata_id: Option<i64> = self.query(move |conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT m.id FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id
                  WHERE m.foreign_artist_id = ?1",
            )?;
            let mut rows = stmt.query_map([id], |r| r.get(0))?;
            rows.next().transpose()
        });
        Some(self.artist_metadata(metadata_id?))
    }

    fn releases_by_recording_ids(&self, ids: &[String]) -> Vec<Arc<ReleaseInfo>> {
        if ids.is_empty() {
            return Vec::new();
        }
        let ids = ids.to_vec();
        let release_ids: Vec<i64> = self.query(move |conn| {
            let marks = vec!["?"; ids.len()].join(", ");
            let mut stmt = conn.prepare(&format!(
                "SELECT DISTINCT album_release_id FROM tracks WHERE foreign_recording_id IN ({marks})
                  ORDER BY album_release_id"
            ))?;
            let rows = stmt.query_map(params_from_iter(ids), |r| r.get(0))?;
            rows.collect()
        });
        release_ids
            .into_iter()
            .filter_map(|id| self.release(id))
            .collect()
    }

    fn files_by_album(&self, album_id: i64) -> Vec<ExistingFile> {
        self.query(move |conn| {
            let mut stmt = conn
                .prepare_cached("SELECT id, path, size FROM track_files WHERE album_id = ?1 ORDER BY id")?;
            let rows = stmt.query_map([album_id], |r| {
                Ok(ExistingFile {
                    id: r.get(0)?,
                    path: r.get(1)?,
                    size: r.get(2)?,
                })
            })?;
            rows.collect()
        })
    }
}

/// The metadata server, never asked by an import that adds no artist:
/// an import of a download or a manual import (`AddNewArtists` false).
pub struct NoRemote;

impl RemoteAlbums for NoRemote {
    fn search_by_mbid(&self, _: &str) -> Result<Vec<Arc<ReleaseInfo>>, String> {
        Ok(Vec::new())
    }
    fn search_by_recording_ids(&self, _: &[String]) -> Result<Vec<Arc<ReleaseInfo>>, String> {
        Ok(Vec::new())
    }
    fn search(&self, _: &str, _: &str) -> Result<Vec<Arc<ReleaseInfo>>, String> {
        Ok(Vec::new())
    }
}

type Found = Result<Vec<Arc<ReleaseInfo>>, String>;

/// `SkyHookProxy` as `ISearchForNewAlbum`, for a scan that adds artists:
/// one request at a time, from the scan's blocking worker. An album of the
/// library is given with the library's releases.
pub struct ServerAlbums<'a> {
    library: &'a DbLibrary,
    metadata: LidarrMetadata,
    handle: tokio::runtime::Handle,
    /// The files to look up, `None` for all.
    only: Option<HashSet<String>>,
    /// The last question and its answer: a group is asked about again
    /// once fingerprinted, with the same words when that found nothing.
    last: RefCell<Option<(Vec<String>, Found)>>,
}

impl<'a> ServerAlbums<'a> {
    pub fn new(
        library: &'a DbLibrary,
        metadata: LidarrMetadata,
        handle: tokio::runtime::Handle,
        only: Option<HashSet<String>>,
    ) -> ServerAlbums<'a> {
        ServerAlbums {
            library,
            metadata,
            handle,
            only,
            last: RefCell::new(None),
        }
    }

    fn ask(
        &self,
        question: Vec<String>,
        request: impl std::future::Future<Output = Result<Vec<AlbumResource>, MetadataError>>,
    ) -> Found {
        if let Some((_, answer)) = self.last.borrow().as_ref().filter(|(q, _)| *q == question) {
            return answer.clone();
        }
        let answer = match self.handle.block_on(request) {
            Ok(albums) => Ok(albums.iter().flat_map(|a| self.releases(a)).collect()),
            Err(MetadataError::NotFound(_)) => Ok(Vec::new()),
            Err(e) => Err(e.to_string()),
        };
        *self.last.borrow_mut() = Some((question, answer.clone()));
        answer
    }

    fn releases(&self, album: &AlbumResource) -> Vec<Arc<ReleaseInfo>> {
        match self.library.album_id_by_foreign_id(&album.id) {
            Some(id) => self.library.releases_by_album(id),
            None => map_album(album, 0, &|id| {
                self.library.artist_by_foreign_id(id).map_or(0, |a| a.id)
            }),
        }
    }
}

impl RemoteAlbums for ServerAlbums<'_> {
    fn asks_about(&self, local: &LocalAlbumRelease) -> bool {
        self.only
            .as_ref()
            .is_none_or(|only| local.local_tracks.iter().any(|t| only.contains(&t.path)))
    }

    fn search_by_mbid(&self, album_mbid: &str) -> Found {
        // The id is a file's tag: anything else would be a path of the URL.
        let Some(id) = uuid_text(album_mbid.trim()) else {
            return Ok(Vec::new());
        };
        if let Some(album) = self.library.album_id_by_foreign_id(&id) {
            return Ok(self.library.releases_by_album(album));
        }
        self.ask(vec![id.clone()], async {
            Ok(vec![self.metadata.album(&id).await?])
        })
    }

    fn search_by_recording_ids(&self, ids: &[String]) -> Found {
        let mut question = vec!["recordings".to_string()];
        question.extend_from_slice(ids);
        self.ask(question, self.metadata.search_by_recording_ids(ids))
    }

    fn search(&self, album: &str, artist: &str) -> Found {
        self.ask(
            vec!["search".into(), album.into(), artist.into()],
            self.metadata.search_albums(album, artist),
        )
    }
}
