//! Lidarr's library in Unarr's database (`migrations/lidarr/0001_music.sql`).
//!
//! Rows are read per request and never cached whole: the track table holds
//! a quarter of a million rows on the maintainer's NAS. The embedded
//! documents stay the original's JSON (parsed here into `Value`s), the
//! timestamps its text with the fraction of a second it wrote.

use rusqlite::{params, params_from_iter, Connection, OptionalExtension, Row};
use serde_json::Value;

/// A JSON column: `Value::Null` when absent or not JSON.
fn json(row: &Row, column: &str) -> rusqlite::Result<Value> {
    let text: Option<String> = row.get(column)?;
    Ok(text
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or(Value::Null))
}

/// `?, ?, ?` for `n` parameters.
fn marks(n: usize) -> String {
    vec!["?"; n.max(1)].join(", ")
}

/// What the metadata server knows about an artist.
#[derive(Debug, Clone, PartialEq)]
pub struct ArtistMetadata {
    pub id: i64,
    pub foreign_artist_id: String,
    pub name: String,
    pub overview: Option<String>,
    pub disambiguation: Option<String>,
    pub artist_type: Option<String>,
    /// `ArtistStatusType`: 0 continuing, 1 ended.
    pub status: i64,
    pub images: Value,
    pub links: Value,
    pub genres: Value,
    pub ratings: Value,
    pub members: Value,
}

impl ArtistMetadata {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(ArtistMetadata {
            id: r.get("m_id")?,
            foreign_artist_id: r.get("foreign_artist_id")?,
            name: r.get("name")?,
            overview: r.get("overview")?,
            disambiguation: r.get("disambiguation")?,
            artist_type: r.get("type")?,
            status: r.get("status")?,
            images: json(r, "images")?,
            links: json(r, "links")?,
            genres: json(r, "genres")?,
            ratings: json(r, "ratings")?,
            members: json(r, "members")?,
        })
    }
}

const METADATA_COLUMNS: &str =
    "m.id AS m_id, m.foreign_artist_id, m.name, m.overview, m.disambiguation, m.type,
    m.status, m.images, m.links, m.genres, m.ratings, m.members";

/// An artist of the library, with its metadata.
#[derive(Debug, Clone, PartialEq)]
pub struct Artist {
    pub id: i64,
    pub clean_name: String,
    pub sort_name: Option<String>,
    pub path: String,
    pub monitored: bool,
    /// `NewItemMonitorTypes`: 0 all, 1 none, 2 new.
    pub monitor_new_items: i64,
    pub quality_profile_id: i64,
    pub metadata_profile_id: i64,
    pub tags: Vec<i64>,
    pub added: Option<String>,
    pub add_options: Value,
    pub last_info_sync: Option<String>,
    pub metadata: ArtistMetadata,
}

impl Artist {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        let tags: Option<String> = r.get("tags")?;
        Ok(Artist {
            id: r.get("id")?,
            clean_name: r.get("clean_name")?,
            sort_name: r.get("sort_name")?,
            path: r.get("path")?,
            monitored: r.get("monitored")?,
            monitor_new_items: r.get("monitor_new_items")?,
            quality_profile_id: r.get("quality_profile_id")?,
            metadata_profile_id: r.get("metadata_profile_id")?,
            tags: tags
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or_default(),
            added: r.get("added")?,
            add_options: json(r, "add_options")?,
            last_info_sync: r.get("last_info_sync")?,
            metadata: ArtistMetadata::from_row(r)?,
        })
    }
}

const ARTIST_SELECT: &str =
    "SELECT a.id, a.clean_name, a.sort_name, a.path, a.monitored, a.monitor_new_items,
    a.quality_profile_id, a.metadata_profile_id, a.tags, a.added, a.add_options, a.last_info_sync, ";

fn artists_where(
    conn: &Connection,
    filter: &str,
    args: &[&dyn rusqlite::ToSql],
) -> anyhow::Result<Vec<Artist>> {
    let sql =
        format!("{ARTIST_SELECT}{METADATA_COLUMNS} FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id {filter}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args, Artist::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every artist, by id.
pub fn list_artists(conn: &Connection) -> anyhow::Result<Vec<Artist>> {
    artists_where(conn, "ORDER BY a.id", &[])
}

pub fn get_artist(conn: &Connection, id: i64) -> anyhow::Result<Option<Artist>> {
    Ok(artists_where(conn, "WHERE a.id = ?1", &[&id])?.into_iter().next())
}

/// The artist's tags alone, as the auto tagging rules changed them.
pub fn set_artist_tags(conn: &Connection, id: i64, tags: &[i64]) -> anyhow::Result<()> {
    let tags = serde_json::to_string(tags)?;
    conn.execute("UPDATE artists SET tags = ?2 WHERE id = ?1", params![id, tags])?;
    Ok(())
}

/// The artist with this MusicBrainz id, or one it had (`FindById`).
pub fn find_artist(conn: &Connection, foreign_artist_id: &str) -> anyhow::Result<Option<Artist>> {
    if let Some(a) = artists_where(conn, "WHERE m.foreign_artist_id = ?1", &[&foreign_artist_id])?
        .into_iter()
        .next()
    {
        return Ok(Some(a));
    }
    let like = format!("%{foreign_artist_id}%");
    Ok(artists_where(
        conn,
        "WHERE m.old_foreign_artist_ids LIKE ?1 ORDER BY a.id",
        &[&like],
    )?
    .into_iter()
    .next())
}

/// The artists of these ids, by id.
pub fn artists_by_ids(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<Artist>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let filter = format!("WHERE a.id IN ({}) ORDER BY a.id", marks(ids.len()));
    let sql =
        format!("{ARTIST_SELECT}{METADATA_COLUMNS} FROM artists a JOIN artist_metadata m ON m.id = a.artist_metadata_id {filter}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(ids), Artist::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn count_artists(conn: &Connection) -> anyhow::Result<i64> {
    Ok(conn.query_row("SELECT count(*) FROM artists", [], |r| r.get(0))?)
}

/// An artist's metadata by its id (an album's or a track's credit).
pub fn get_metadata(conn: &Connection, id: i64) -> anyhow::Result<Option<ArtistMetadata>> {
    let sql = format!("SELECT {METADATA_COLUMNS} FROM artist_metadata m WHERE m.id = ?1");
    Ok(conn.query_row(&sql, [id], ArtistMetadata::from_row).optional()?)
}

/// An album, with the id of the artist it is credited to (0 when the
/// artist is not in the library).
#[derive(Debug, Clone, PartialEq)]
pub struct Album {
    pub id: i64,
    pub foreign_album_id: String,
    pub artist_metadata_id: i64,
    pub artist_id: i64,
    pub title: String,
    pub overview: Option<String>,
    pub disambiguation: Option<String>,
    pub images: Value,
    pub links: Value,
    pub genres: Value,
    pub ratings: Value,
    pub monitored: bool,
    pub any_release_ok: bool,
    pub profile_id: i64,
    pub album_type: String,
    pub secondary_types: Value,
    pub release_date: Option<String>,
    pub added: Option<String>,
    pub add_options: Value,
    pub last_search_time: Option<String>,
}

const ALBUM_SELECT: &str = "SELECT b.id, b.foreign_album_id, b.artist_metadata_id, coalesce(a.id, 0) AS artist_id,
    b.title, b.overview, b.disambiguation, b.images, b.links, b.genres, b.ratings, b.monitored, b.any_release_ok,
    coalesce(b.profile_id, 0) AS profile_id, b.album_type, b.secondary_types, b.release_date, b.added,
    b.add_options, b.last_search_time
    FROM albums b LEFT JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id";

impl Album {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Album {
            id: r.get("id")?,
            foreign_album_id: r.get("foreign_album_id")?,
            artist_metadata_id: r.get("artist_metadata_id")?,
            artist_id: r.get("artist_id")?,
            title: r.get("title")?,
            overview: r.get("overview")?,
            disambiguation: r.get("disambiguation")?,
            images: json(r, "images")?,
            links: json(r, "links")?,
            genres: json(r, "genres")?,
            ratings: json(r, "ratings")?,
            monitored: r.get("monitored")?,
            any_release_ok: r.get("any_release_ok")?,
            profile_id: r.get("profile_id")?,
            album_type: r.get("album_type")?,
            secondary_types: json(r, "secondary_types")?,
            release_date: r.get("release_date")?,
            added: r.get("added")?,
            add_options: json(r, "add_options")?,
            last_search_time: r.get("last_search_time")?,
        })
    }
}

/// Albums matching `filter` (a `WHERE …` and `ORDER BY …` over `b` and `a`).
pub fn albums_where(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> anyhow::Result<Vec<Album>> {
    let sql = format!("{ALBUM_SELECT} {filter}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args, Album::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get_album(conn: &Connection, id: i64) -> anyhow::Result<Option<Album>> {
    Ok(albums_where(conn, "WHERE b.id = ?1", [id])?.into_iter().next())
}

pub fn albums_by_ids(conn: &Connection, ids: &[i64]) -> anyhow::Result<Vec<Album>> {
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    albums_where(
        conn,
        &format!("WHERE b.id IN ({}) ORDER BY b.id", marks(ids.len())),
        params_from_iter(ids),
    )
}

/// The albums credited to an artist's metadata.
pub fn albums_of_metadata(conn: &Connection, artist_metadata_id: i64) -> anyhow::Result<Vec<Album>> {
    albums_where(
        conn,
        "WHERE b.artist_metadata_id = ?1 ORDER BY b.id",
        [artist_metadata_id],
    )
}

/// A release of an album.
#[derive(Debug, Clone)]
pub struct AlbumRelease {
    pub id: i64,
    pub album_id: i64,
    pub foreign_release_id: String,
    pub title: String,
    pub status: String,
    pub duration: i64,
    pub track_count: i64,
    pub media: Value,
    pub disambiguation: Option<String>,
    pub country: Value,
    pub label: Value,
    pub release_date: Option<String>,
    pub monitored: bool,
}

impl AlbumRelease {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(AlbumRelease {
            id: r.get("id")?,
            album_id: r.get("album_id")?,
            foreign_release_id: r.get("foreign_release_id")?,
            title: r.get("title")?,
            status: r.get("status")?,
            duration: r.get("duration")?,
            track_count: r.get::<_, Option<i64>>("track_count")?.unwrap_or(0),
            media: json(r, "media")?,
            disambiguation: r.get("disambiguation")?,
            country: json(r, "country")?,
            label: json(r, "label")?,
            release_date: r.get("release_date")?,
            monitored: r.get("monitored")?,
        })
    }
}

/// The releases of these albums, by album then id.
pub fn releases_of_albums(conn: &Connection, album_ids: &[i64]) -> anyhow::Result<Vec<AlbumRelease>> {
    if album_ids.is_empty() {
        return Ok(Vec::new());
    }
    let sql = format!(
        "SELECT * FROM album_releases WHERE album_id IN ({}) ORDER BY album_id, id",
        marks(album_ids.len())
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(params_from_iter(album_ids), AlbumRelease::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Every release, by album then id: for the album list of a whole
/// library, where one query beats a thousand.
pub fn all_releases(conn: &Connection) -> anyhow::Result<Vec<AlbumRelease>> {
    let mut stmt = conn.prepare("SELECT * FROM album_releases ORDER BY album_id, id")?;
    let rows = stmt.query_map([], AlbumRelease::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get_release(conn: &Connection, id: i64) -> anyhow::Result<Option<AlbumRelease>> {
    Ok(conn
        .query_row(
            "SELECT * FROM album_releases WHERE id = ?1",
            [id],
            AlbumRelease::from_row,
        )
        .optional()?)
}

/// A track of a release.
#[derive(Debug, Clone)]
pub struct Track {
    pub id: i64,
    pub foreign_track_id: String,
    pub foreign_recording_id: String,
    pub album_release_id: i64,
    pub artist_metadata_id: i64,
    pub title: Option<String>,
    pub explicit: bool,
    pub track_file_id: i64,
    pub ratings: Value,
    pub duration: i64,
    pub medium_number: i64,
    pub absolute_track_number: i64,
    pub track_number: Option<String>,
    /// The album of its release.
    pub album_id: i64,
}

const TRACK_SELECT: &str = "SELECT t.id, t.foreign_track_id, t.foreign_recording_id, t.album_release_id,
    t.artist_metadata_id, t.title, t.explicit, t.track_file_id, t.ratings, t.duration, t.medium_number,
    t.absolute_track_number, t.track_number, r.album_id
    FROM tracks t JOIN album_releases r ON r.id = t.album_release_id";

impl Track {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(Track {
            id: r.get("id")?,
            foreign_track_id: r.get("foreign_track_id")?,
            foreign_recording_id: r.get("foreign_recording_id")?,
            album_release_id: r.get("album_release_id")?,
            artist_metadata_id: r.get("artist_metadata_id")?,
            title: r.get("title")?,
            explicit: r.get("explicit")?,
            track_file_id: r.get("track_file_id")?,
            ratings: json(r, "ratings")?,
            duration: r.get("duration")?,
            medium_number: r.get("medium_number")?,
            absolute_track_number: r.get("absolute_track_number")?,
            track_number: r.get("track_number")?,
            album_id: r.get("album_id")?,
        })
    }
}

/// Tracks matching `filter` (over `t` and `r`, the release).
pub fn tracks_where(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> anyhow::Result<Vec<Track>> {
    let sql = format!("{TRACK_SELECT} {filter}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args, Track::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get_track(conn: &Connection, id: i64) -> anyhow::Result<Option<Track>> {
    Ok(tracks_where(conn, "WHERE t.id = ?1", [id])?.into_iter().next())
}

/// A file on disk with what its tags said.
#[derive(Debug, Clone)]
pub struct TrackFile {
    pub id: i64,
    pub album_id: i64,
    pub path: String,
    pub size: i64,
    pub quality: Value,
    pub scene_name: Option<String>,
    pub release_group: Option<String>,
    pub media_info: Value,
    pub date_added: String,
    pub modified: String,
    pub original_file_path: Option<String>,
    pub indexer_flags: i64,
}

impl TrackFile {
    fn from_row(r: &Row) -> rusqlite::Result<Self> {
        Ok(TrackFile {
            id: r.get("id")?,
            album_id: r.get("album_id")?,
            path: r.get("path")?,
            size: r.get("size")?,
            quality: json(r, "quality")?,
            scene_name: r.get("scene_name")?,
            release_group: r.get("release_group")?,
            media_info: json(r, "media_info")?,
            date_added: r.get("date_added")?,
            modified: r.get("modified")?,
            original_file_path: r.get("original_file_path")?,
            indexer_flags: r.get("indexer_flags")?,
        })
    }
}

/// Track files matching `filter` (over `f`).
pub fn track_files_where(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> anyhow::Result<Vec<TrackFile>> {
    let sql = format!("SELECT f.* FROM track_files f {filter}");
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args, TrackFile::from_row)?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub fn get_track_file(conn: &Connection, id: i64) -> anyhow::Result<Option<TrackFile>> {
    Ok(track_files_where(conn, "WHERE f.id = ?1", [id])?
        .into_iter()
        .next())
}

/// An artist's counts, as `ArtistStatisticsRepository` sums them.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Statistics {
    pub album_count: i64,
    pub track_file_count: i64,
    pub track_count: i64,
    pub total_track_count: i64,
    pub size_on_disk: i64,
}

/// Per album of the monitored releases: its counts. `artist_id` narrows to
/// one artist's albums, `album_ids` to those albums.
///
/// `ArtistStatisticsRepository.MapResults`: the tracks of each album's
/// monitored release; `TotalTrackCount` all of them, `TrackCount` those
/// with a file or of a monitored album already released, `TrackFileCount`
/// those with a file; `SizeOnDisk` the sum of the album's distinct files.
pub fn album_statistics(
    conn: &Connection,
    artist_id: Option<i64>,
    now: &str,
) -> anyhow::Result<Vec<(i64, i64, Statistics)>> {
    statistics_where(
        conn,
        if artist_id.is_some() {
            "WHERE a.id = ?2"
        } else {
            "WHERE ?2 IS NULL"
        },
        params![now, artist_id],
    )
}

/// [`album_statistics`] of these albums alone: a page of a list, which
/// needs no other album's counts.
pub fn album_statistics_of(
    conn: &Connection,
    album_ids: &[i64],
    now: &str,
) -> anyhow::Result<Vec<(i64, i64, Statistics)>> {
    if album_ids.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<String> = album_ids.iter().map(i64::to_string).collect();
    statistics_where(
        conn,
        &format!("WHERE b.id IN ({}) AND ?2 IS NULL", ids.join(", ")),
        params![now, Option::<i64>::None],
    )
}

fn statistics_where(
    conn: &Connection,
    filter: &str,
    args: impl rusqlite::Params,
) -> anyhow::Result<Vec<(i64, i64, Statistics)>> {
    let sql = format!(
        "SELECT a.id AS artist_id, b.id AS album_id,
            count(t.id) AS total,
            sum(CASE WHEN t.track_file_id > 0 OR (b.monitored = 1 AND b.release_date <= ?1) THEN 1 ELSE 0 END) AS tracks,
            sum(CASE WHEN t.track_file_id > 0 THEN 1 ELSE 0 END) AS files,
            (SELECT coalesce(sum(f.size), 0) FROM track_files f WHERE f.album_id = b.id) AS size
         FROM albums b
         JOIN artists a ON a.artist_metadata_id = b.artist_metadata_id
         JOIN album_releases r ON r.album_id = b.id AND r.monitored = 1
         LEFT JOIN tracks t ON t.album_release_id = r.id
         {filter}
         GROUP BY a.id, b.id"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map(args, |r| {
        Ok((
            r.get::<_, i64>("artist_id")?,
            r.get::<_, i64>("album_id")?,
            Statistics {
                album_count: 1,
                track_file_count: r.get::<_, Option<i64>>("files")?.unwrap_or(0),
                track_count: r.get::<_, Option<i64>>("tracks")?.unwrap_or(0),
                total_track_count: r.get::<_, Option<i64>>("total")?.unwrap_or(0),
                size_on_disk: r.get("size")?,
            },
        ))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// A metadata profile.
#[derive(Debug, Clone)]
pub struct MetadataProfile {
    pub id: i64,
    pub name: String,
    pub primary_album_types: Value,
    pub secondary_album_types: Value,
    pub release_statuses: Value,
}

pub fn list_metadata_profiles(conn: &Connection) -> anyhow::Result<Vec<MetadataProfile>> {
    let mut stmt = conn.prepare("SELECT * FROM metadata_profiles ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(MetadataProfile {
            id: r.get("id")?,
            name: r.get("name")?,
            primary_album_types: json(r, "primary_album_types")?,
            secondary_album_types: json(r, "secondary_album_types")?,
            release_statuses: json(r, "release_statuses")?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// An entry of the import lists' exclusions.
#[derive(Debug, Clone)]
pub struct ImportListExclusion {
    pub id: i64,
    pub foreign_id: String,
    pub name: String,
}

pub fn list_import_list_exclusions(conn: &Connection) -> anyhow::Result<Vec<ImportListExclusion>> {
    let mut stmt = conn.prepare("SELECT id, foreign_id, name FROM import_list_exclusions ORDER BY id")?;
    let rows = stmt.query_map([], |r| {
        Ok(ImportListExclusion {
            id: r.get(0)?,
            foreign_id: r.get(1)?,
            name: r.get(2)?,
        })
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

/// Lidarr's naming settings, the original's defaults when none is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamingConfig {
    pub rename_tracks: bool,
    pub replace_illegal_characters: bool,
    pub colon_replacement_format: i64,
    pub standard_track_format: String,
    pub multi_disc_track_format: String,
    pub artist_folder_format: String,
}

impl Default for NamingConfig {
    /// `NamingConfig.Default` of the pin.
    fn default() -> Self {
        NamingConfig {
            rename_tracks: false,
            replace_illegal_characters: true,
            colon_replacement_format: 4,
            standard_track_format:
                "{Album Title} ({Release Year})/{Artist Name} - {Album Title} - {track:00} - {Track Title}"
                    .into(),
            multi_disc_track_format:
                "{Album Title} ({Release Year})/{Medium Format} {medium:00}/{Artist Name} - \
                                      {Album Title} - {track:00} - {Track Title}"
                    .into(),
            artist_folder_format: "{Artist Name}".into(),
        }
    }
}

pub fn naming(conn: &Connection) -> anyhow::Result<NamingConfig> {
    let stored = conn
        .query_row(
            "SELECT rename_tracks, replace_illegal_characters, colon_replacement_format, standard_track_format,
                multi_disc_track_format, artist_folder_format FROM naming_config WHERE id = 1",
            [],
            |r| {
                Ok((
                    r.get::<_, bool>(0)?,
                    r.get::<_, bool>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, Option<String>>(3)?,
                    r.get::<_, Option<String>>(4)?,
                    r.get::<_, Option<String>>(5)?,
                ))
            },
        )
        .optional()?;
    let default = NamingConfig::default();
    Ok(match stored {
        None => default,
        Some((rename, replace, colon, standard, multi, folder)) => NamingConfig {
            rename_tracks: rename,
            replace_illegal_characters: replace,
            colon_replacement_format: colon,
            standard_track_format: standard.unwrap_or(default.standard_track_format),
            multi_disc_track_format: multi.unwrap_or(default.multi_disc_track_format),
            artist_folder_format: folder.unwrap_or(default.artist_folder_format),
        },
    })
}

/// `NamingConfigService.Save`.
pub fn set_naming(conn: &Connection, n: &NamingConfig) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO naming_config (id, rename_tracks, replace_illegal_characters, colon_replacement_format,
                                    standard_track_format, multi_disc_track_format, artist_folder_format)
         VALUES (1, ?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT (id) DO UPDATE SET rename_tracks = ?1, replace_illegal_characters = ?2,
             colon_replacement_format = ?3, standard_track_format = ?4, multi_disc_track_format = ?5,
             artist_folder_format = ?6",
        rusqlite::params![
            n.rename_tracks,
            n.replace_illegal_characters,
            n.colon_replacement_format,
            n.standard_track_format,
            n.multi_disc_track_format,
            n.artist_folder_format
        ],
    )?;
    Ok(())
}

pub fn get_metadata_profile(conn: &Connection, id: i64) -> anyhow::Result<Option<MetadataProfile>> {
    Ok(list_metadata_profiles(conn)?.into_iter().find(|p| p.id == id))
}

/// A metadata profile written under its id, new or not.
pub fn save_metadata_profile(conn: &Connection, p: &MetadataProfile) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO metadata_profiles (id, name, primary_album_types, secondary_album_types, release_statuses)
         VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (id) DO UPDATE SET name = ?2, primary_album_types = ?3, secondary_album_types = ?4,
             release_statuses = ?5",
        rusqlite::params![
            p.id,
            p.name,
            p.primary_album_types.to_string(),
            p.secondary_album_types.to_string(),
            p.release_statuses.to_string()
        ],
    )?;
    Ok(())
}

pub fn delete_metadata_profile(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM metadata_profiles WHERE id = ?1", [id])?;
    Ok(())
}

pub fn get_import_list_exclusion(conn: &Connection, id: i64) -> anyhow::Result<Option<ImportListExclusion>> {
    Ok(list_import_list_exclusions(conn)?
        .into_iter()
        .find(|e| e.id == id))
}

/// An exclusion written under its id, new or not.
pub fn save_import_list_exclusion(conn: &Connection, e: &ImportListExclusion) -> anyhow::Result<()> {
    conn.execute(
        "INSERT INTO import_list_exclusions (id, foreign_id, name) VALUES (?1, ?2, ?3)
         ON CONFLICT (id) DO UPDATE SET foreign_id = ?2, name = ?3",
        rusqlite::params![e.id, e.foreign_id, e.name],
    )?;
    Ok(())
}

pub fn delete_import_list_exclusion(conn: &Connection, id: i64) -> anyhow::Result<()> {
    conn.execute("DELETE FROM import_list_exclusions WHERE id = ?1", [id])?;
    Ok(())
}

/// Every artist's path by its id (`AllArtistPaths`).
pub fn all_artist_paths(conn: &Connection) -> anyhow::Result<Vec<(i64, String)>> {
    let mut stmt = conn.prepare("SELECT id, path FROM artists ORDER BY id")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    Ok(rows.collect::<Result<_, _>>()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_library_reads() {
        let db = crate::Db::open_in_memory_for(crate::Personality::Lidarr).unwrap();
        let (artists, stats, naming) = db
            .call_blocking(|c| {
                Ok((
                    list_artists(c)?.len(),
                    album_statistics(c, None, "2026-01-01T00:00:00Z")?.len(),
                    naming(c)?,
                ))
            })
            .unwrap();
        assert_eq!((artists, stats), (0, 0));
        assert_eq!(naming, NamingConfig::default());
    }
}
