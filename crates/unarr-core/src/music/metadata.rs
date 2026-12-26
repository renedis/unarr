//! Lidarr's `SkyHookProxy`, the read side identification asks
//! (docs/phase-6-lidarr.md, 6c point 3, decision 4, A): `album/{id}`,
//! `search?type=album` and `search/fingerprint` at `api.lidarr.audio/api/v0.4/`
//! or the `MetadataSource` setting's URL, and `MapAlbum`, `MapRelease` and
//! `MapTrack` from the server's resources to releases. Adding and refreshing
//! are 6d's.

use std::sync::Arc;

use chrono::NaiveDate;
use serde::Deserialize;
use serde_json::Value;

use super::identification::model::{AlbumInfo, ArtistRef, Medium, ReleaseInfo, TrackInfo};
use crate::metadata::Upstreams;

/// `MetadataRequestBuilder`'s default: the official server.
pub const DEFAULT_METADATA_URL: &str = "https://api.lidarr.audio/api/v0.4/";

/// `NonAudioMedia`: media whose tracks are left out.
const NON_AUDIO_MEDIA: &[&str] = &[
    "DVD",
    "DVD-Video",
    "Blu-ray",
    "HD-DVD",
    "VCD",
    "SVCD",
    "UMD",
    "VHS",
];
/// `SkippedTracks`.
const SKIPPED_TRACKS: &[&str] = &["[data track]"];

/// Json.NET reads properties whatever their case, and the server writes
/// some capitalised (`Releases`, `Tracks`): the keys are lowered first.
pub fn lower_keys(v: Value) -> Value {
    match v {
        Value::Object(o) => Value::Object(
            o.into_iter()
                .map(|(k, v)| (k.to_lowercase(), lower_keys(v)))
                .collect(),
        ),
        Value::Array(a) => Value::Array(a.into_iter().map(lower_keys).collect()),
        v => v,
    }
}

fn null_as_default<'de, D, T>(d: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(d)?.unwrap_or_default())
}

/// `ArtistResource`, the fields read here.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ArtistResource {
    #[serde(deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(deserialize_with = "null_as_default")]
    pub artistname: String,
    #[serde(deserialize_with = "null_as_default")]
    pub artistaliases: Vec<String>,
}

/// `TrackResource`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct TrackResource {
    #[serde(deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(deserialize_with = "null_as_default")]
    pub oldids: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub artistid: String,
    #[serde(deserialize_with = "null_as_default")]
    pub recordingid: String,
    #[serde(deserialize_with = "null_as_default")]
    pub oldrecordingids: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub trackname: String,
    #[serde(deserialize_with = "null_as_default")]
    pub tracknumber: String,
    #[serde(deserialize_with = "null_as_default")]
    pub trackposition: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub durationms: i64,
    #[serde(deserialize_with = "null_as_default")]
    pub mediumnumber: i32,
}

/// `MediumResource`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct MediumResource {
    #[serde(deserialize_with = "null_as_default")]
    pub name: String,
    #[serde(deserialize_with = "null_as_default")]
    pub position: i32,
    #[serde(deserialize_with = "null_as_default")]
    pub format: String,
}

/// `ReleaseResource`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct ReleaseResource {
    #[serde(deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(deserialize_with = "null_as_default")]
    pub oldids: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(deserialize_with = "null_as_default")]
    pub status: String,
    #[serde(deserialize_with = "null_as_default")]
    pub disambiguation: String,
    #[serde(deserialize_with = "null_as_default")]
    pub country: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub label: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub media: Vec<MediumResource>,
    pub releasedate: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub tracks: Vec<TrackResource>,
}

/// `AlbumResource`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(default)]
pub struct AlbumResource {
    #[serde(deserialize_with = "null_as_default")]
    pub id: String,
    #[serde(deserialize_with = "null_as_default")]
    pub title: String,
    #[serde(rename = "type", deserialize_with = "null_as_default")]
    pub album_type: String,
    #[serde(deserialize_with = "null_as_default")]
    pub secondarytypes: Vec<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub releasestatuses: Vec<String>,
    pub releasedate: Option<String>,
    #[serde(deserialize_with = "null_as_default")]
    pub artistid: String,
    #[serde(deserialize_with = "null_as_default")]
    pub artists: Vec<ArtistResource>,
    pub releases: Option<Vec<ReleaseResource>>,
}

impl AlbumResource {
    /// From the server's JSON, its keys in any case.
    pub fn from_json(v: Value) -> Result<AlbumResource, serde_json::Error> {
        serde_json::from_value(lower_keys(v))
    }
}

/// `Guid.TryParse` then `ToString()`.
pub fn uuid_text(s: &str) -> Option<String> {
    let t = s.trim_matches(['{', '}', '(', ')']);
    let hex: String = t.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    if t.contains('-')
        && ![8, 13, 18, 23]
            .iter()
            .all(|&i| t.as_bytes().get(i) == Some(&b'-'))
    {
        return None;
    }
    let h = hex.to_lowercase();
    Some(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

/// The date part of a `DateTime?` as the server writes it.
fn date(s: Option<&str>) -> Option<NaiveDate> {
    let s = s?;
    NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()
}

fn map_artist(r: &ArtistResource, library_id: i64) -> Arc<ArtistRef> {
    Arc::new(ArtistRef {
        id: library_id,
        foreign_artist_id: r.id.clone(),
        name: r.artistname.clone(),
    })
}

/// `MapAlbum` with `MapRelease` and `MapTrack`: the album's releases with
/// at least one audio track. `artist_ids` gives the library's metadata id
/// of an artist it holds, 0 otherwise.
pub fn map_album(
    r: &AlbumResource,
    album_id: i64,
    artist_ids: &dyn Fn(&str) -> i64,
) -> Vec<Arc<ReleaseInfo>> {
    let artists: Vec<Arc<ArtistRef>> = r
        .artists
        .iter()
        .map(|a| map_artist(a, artist_ids(&a.id)))
        .collect();
    let artist_of = |id: &str| -> Arc<ArtistRef> {
        artists
            .iter()
            .find(|a| a.foreign_artist_id == id)
            .cloned()
            .unwrap_or_else(|| {
                Arc::new(ArtistRef {
                    foreign_artist_id: id.to_string(),
                    ..Default::default()
                })
            })
    };
    let album = Arc::new(AlbumInfo {
        id: album_id,
        foreign_album_id: r.id.clone(),
        title: r.title.clone(),
        release_date: date(r.releasedate.as_deref()),
        album_type: r.album_type.clone(),
        secondary_types: r.secondarytypes.clone(),
        artist: artist_of(&r.artistid),
    });
    let mut releases: Vec<ReleaseInfo> = r
        .releases
        .iter()
        .flatten()
        .map(|rel| map_release(rel, &album, &artist_of))
        .filter(|x| x.track_count > 0)
        .collect();
    // `MaxBy(TrackCount)`: the first of the longest is monitored.
    if let Some(max) = releases.iter().map(|x| x.track_count).max() {
        if let Some(first) = releases.iter_mut().find(|x| x.track_count == max) {
            first.monitored = true;
        }
    }
    releases.into_iter().map(Arc::new).collect()
}

/// `MapRelease`.
fn map_release(
    r: &ReleaseResource,
    album: &Arc<AlbumInfo>,
    artist_of: &dyn Fn(&str) -> Arc<ArtistRef>,
) -> ReleaseInfo {
    let mut media: Vec<Medium> = r
        .media
        .iter()
        .map(|m| Medium {
            name: m.name.clone(),
            number: m.position,
            format: m.format.clone(),
        })
        .collect();
    let all_tracks: Vec<TrackInfo> = r
        .tracks
        .iter()
        .map(|t| TrackInfo {
            foreign_track_id: t.id.clone(),
            old_foreign_track_ids: t.oldids.clone(),
            foreign_recording_id: t.recordingid.clone(),
            old_foreign_recording_ids: t.oldrecordingids.clone(),
            title: t.trackname.clone(),
            track_number: t.tracknumber.clone(),
            absolute_track_number: t.trackposition,
            duration: t.durationms,
            medium_number: t.mediumnumber,
            artist: artist_of(&t.artistid),
            ..Default::default()
        })
        .collect();
    if media.is_empty() {
        let mut numbers: Vec<i32> = Vec::new();
        for t in &all_tracks {
            if !numbers.contains(&t.medium_number) {
                numbers.push(t.medium_number);
            }
        }
        media = numbers
            .into_iter()
            .map(|n| Medium {
                name: "Unknown".into(),
                number: n,
                format: "Unknown".into(),
            })
            .collect();
    }
    let audio: Vec<i32> = media
        .iter()
        .filter(|m| !NON_AUDIO_MEDIA.contains(&m.format.as_str()))
        .map(|m| m.number)
        .collect();
    let tracks: Vec<TrackInfo> = all_tracks
        .into_iter()
        .filter(|t| audio.contains(&t.medium_number) && !SKIPPED_TRACKS.contains(&t.title.as_str()))
        .collect();
    let used: Vec<i32> = tracks.iter().map(|t| t.medium_number).collect();
    media.retain(|m| used.contains(&m.number));
    ReleaseInfo {
        id: 0,
        album_id: album.id,
        foreign_release_id: r.id.clone(),
        old_foreign_release_ids: r.oldids.clone(),
        title: r.title.clone(),
        status: r.status.clone(),
        label: r.label.clone(),
        disambiguation: r.disambiguation.clone(),
        country: r.country.clone(),
        release_date: date(r.releasedate.as_deref()),
        track_count: tracks.len() as i32,
        media,
        monitored: false,
        tracks,
        album: album.clone(),
    }
}

/// Why the server could not answer (`SkyHookException` and the HTTP
/// errors the original turns into it).
#[derive(Debug, thiserror::Error)]
pub enum MetadataError {
    #[error("album {0} not found")]
    NotFound(String),
    #[error("{0}")]
    Unavailable(String),
}

/// The client of `api.lidarr.audio` (or the `MetadataSource` mirror).
#[derive(Clone)]
pub struct LidarrMetadata {
    pub client: reqwest::Client,
    pub upstreams: Upstreams,
    /// The base URL, the official server's unless `MetadataSource` is set.
    pub base: String,
}

impl LidarrMetadata {
    pub fn new(
        client: reqwest::Client,
        upstreams: Upstreams,
        metadata_source: Option<&str>,
    ) -> LidarrMetadata {
        let base = match metadata_source.map(str::trim).filter(|s| !s.is_empty()) {
            Some(s) if s.ends_with('/') => s.to_string(),
            Some(s) => format!("{s}/"),
            None => DEFAULT_METADATA_URL.to_string(),
        };
        LidarrMetadata {
            client,
            upstreams,
            base,
        }
    }

    async fn send(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<(reqwest::StatusCode, Value), MetadataError> {
        let response = request
            .header(
                reqwest::header::USER_AGENT,
                crate::http::servarr_proxy_user_agent(crate::Personality::Lidarr),
            )
            .header(reqwest::header::ACCEPT, "application/json")
            .send()
            .await
            .map_err(|e| MetadataError::Unavailable(format!("Unable to communicate with LidarrAPI. {e}")))?;
        let status = response.status();
        let body = crate::http::read_body(response, crate::http::MAX_RESPONSE_BYTES)
            .await
            .map_err(|e| MetadataError::Unavailable(e.to_string()))?;
        let value = serde_json::from_slice(&body).unwrap_or(Value::Null);
        Ok((status, value))
    }

    /// `GetAlbumInfo`'s request: `album/{id}`.
    pub async fn album(&self, foreign_album_id: &str) -> Result<AlbumResource, MetadataError> {
        let url = self
            .upstreams
            .url(&format!("{}album/{foreign_album_id}", self.base));
        let (status, body) = self.send(self.client.get(url)).await?;
        match status.as_u16() {
            200..=299 => AlbumResource::from_json(body)
                .map_err(|_| MetadataError::Unavailable("Invalid response received from LidarrAPI.".into())),
            404 => Err(MetadataError::NotFound(foreign_album_id.to_string())),
            503 => Err(MetadataError::Unavailable(
                "Unable to communicate with LidarrAPI. Service temporarily unavailable (503).".into(),
            )),
            s => Err(MetadataError::Unavailable(format!("HTTP {s}"))),
        }
    }

    fn list(
        status: reqwest::StatusCode,
        body: Value,
        what: &str,
    ) -> Result<Vec<AlbumResource>, MetadataError> {
        if status.as_u16() == 503 {
            return Err(MetadataError::Unavailable(format!(
                "{what} failed. LidarrAPI Temporarily Unavailable (503)"
            )));
        }
        if !status.is_success() {
            return Err(MetadataError::Unavailable(format!(
                "{what} failed. Unable to communicate with LidarrAPI. HTTP {status}"
            )));
        }
        let Value::Array(items) = body else {
            return Err(MetadataError::Unavailable(format!(
                "{what} failed. Invalid response received from LidarrAPI."
            )));
        };
        items
            .into_iter()
            .map(AlbumResource::from_json)
            .collect::<Result<_, _>>()
            .map_err(|_| {
                MetadataError::Unavailable(format!(
                    "{what} failed. Invalid response received from LidarrAPI."
                ))
            })
    }

    /// `GetArtistInfo`'s and `GetAlbumInfo`'s request: `{route}/{id}`,
    /// the server's JSON with its keys lowered. `Ok(None)` when the server
    /// does not know the id (404), the original's `*NotFoundException`.
    pub async fn entity(&self, route: &str, id: &str) -> Result<Option<Value>, MetadataError> {
        let url = self.upstreams.url(&format!("{}{route}/{id}", self.base));
        let (status, body) = self.send(self.client.get(url)).await?;
        match status.as_u16() {
            200..=299 => Ok(Some(lower_keys(body))),
            404 => Ok(None),
            400 => Err(MetadataError::Unavailable(format!("BadRequest: {id}"))),
            503 => Err(MetadataError::Unavailable(
                "Unable to communicate with LidarrAPI. Service temporarily unavailable (503).".into(),
            )),
            s => Err(MetadataError::Unavailable(format!("HTTP {s}"))),
        }
    }

    /// `search?type={kind}&query={term}` (with `artist` and `includeTracks`
    /// for albums): the server's list, keys lowered.
    pub async fn search(
        &self,
        kind: &str,
        term: &str,
        artist: Option<&str>,
    ) -> Result<Vec<Value>, MetadataError> {
        let url = self.upstreams.url(&format!("{}search", self.base));
        let mut query = vec![
            ("type", kind.to_string()),
            ("query", term.to_lowercase().trim().to_string()),
        ];
        if let Some(artist) = artist {
            query.push(("artist", artist.to_lowercase().trim().to_string()));
            query.push(("includeTracks", "1".to_string()));
        }
        let what = format!("Search for '{term}'");
        let (status, body) = self.send(self.client.get(url).query(&query)).await?;
        if status.as_u16() == 503 {
            return Err(MetadataError::Unavailable(format!(
                "{what} failed. LidarrAPI Temporarily Unavailable (503)"
            )));
        }
        if !status.is_success() {
            return Err(MetadataError::Unavailable(format!(
                "{what} failed. Unable to communicate with LidarrAPI. HTTP {status}"
            )));
        }
        match lower_keys(body) {
            Value::Array(items) => Ok(items),
            _ => Err(MetadataError::Unavailable(format!(
                "{what} failed. Invalid response received from LidarrAPI."
            ))),
        }
    }

    /// `SearchForNewAlbum(title, artist)`'s request (not the `mbid:` form,
    /// which is [`LidarrMetadata::album`]).
    pub async fn search_albums(
        &self,
        title: &str,
        artist: &str,
    ) -> Result<Vec<AlbumResource>, MetadataError> {
        let url = self.upstreams.url(&format!("{}search", self.base));
        let query = [
            ("type", "album".to_string()),
            ("query", title.to_lowercase().trim().to_string()),
            ("artist", artist.to_lowercase().trim().to_string()),
            ("includeTracks", "1".to_string()),
        ];
        let (status, body) = self.send(self.client.get(url).query(&query)).await?;
        Self::list(status, body, &format!("Search for '{title}'"))
    }

    /// `SearchForNewAlbumByRecordingIds`: `POST search/fingerprint` with the
    /// ids as a JSON list.
    pub async fn search_by_recording_ids(&self, ids: &[String]) -> Result<Vec<AlbumResource>, MetadataError> {
        let mut distinct: Vec<&String> = Vec::new();
        for i in ids.iter().filter(|i| !i.trim().is_empty()) {
            if !distinct.contains(&i) {
                distinct.push(i);
            }
        }
        let url = self.upstreams.url(&format!("{}search/fingerprint", self.base));
        let (status, body) = self
            .send(
                self.client
                    .post(url)
                    .header(reqwest::header::CONTENT_TYPE, "application/json")
                    .body(serde_json::to_string(&distinct).unwrap_or_default()),
            )
            .await?;
        Self::list(status, body, "Search by fingerprint")
    }
}

#[cfg(test)]
mod tests;
