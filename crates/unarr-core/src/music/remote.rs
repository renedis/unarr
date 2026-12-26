//! The metadata server's resources mapped to the library's rows, as
//! `SkyHookProxy` maps them (`MapArtistMetadata`, `MapAlbum`, `MapRelease`,
//! `MapTrack`), and `FilterAlbums` by a metadata profile. The resources
//! come as JSON with their keys lowered ([`super::metadata::lower_keys`]);
//! what is stored as JSON is stored in the original's shapes.

use chrono::NaiveDate;
use serde_json::{json, Value};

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

/// `PrimaryAlbumType`, by id.
pub const PRIMARY_TYPES: &[&str] = &["Album", "EP", "Single", "Broadcast", "Other"];
/// `SecondaryAlbumType`, by id.
pub const SECONDARY_TYPES: &[&str] = &[
    "Studio",
    "Compilation",
    "Soundtrack",
    "Spokenword",
    "Interview",
    "Audiobook",
    "Live",
    "Remix",
    "DJ-mix",
    "Mixtape/Street",
    "Demo",
    "Audio drama",
];
/// `ReleaseStatus`, by id.
pub const RELEASE_STATUSES: &[&str] = &["Official", "Promotion", "Bootleg", "Pseudo-Release"];

fn text(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

fn opt_text(v: &Value, key: &str) -> Option<String> {
    v[key].as_str().map(str::to_string)
}

fn strings(v: &Value, key: &str) -> Vec<String> {
    v[key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().map(str::to_string))
        .collect()
}

/// A `DateTime?` of the server as the library stores it.
pub fn date(v: &Value) -> Option<String> {
    let s = v.as_str()?;
    let day = NaiveDate::parse_from_str(s.get(..10)?, "%Y-%m-%d").ok()?;
    Some(format!("{}T00:00:00Z", day.format("%Y-%m-%d")))
}

/// `MapRatings`.
fn ratings(v: &Value) -> Value {
    if !v.is_object() {
        return json!({"votes": 0, "value": 0});
    }
    json!({
        "votes": v["count"].as_i64().unwrap_or(0),
        "value": v["value"].as_f64().map(|f| json!(f)).unwrap_or(json!(0)),
    })
}

/// `MapCoverType`.
fn cover_type(name: &str) -> &'static str {
    match name.to_lowercase().as_str() {
        "poster" => "poster",
        "banner" => "banner",
        "fanart" => "fanart",
        "cover" => "cover",
        "disc" => "disc",
        "logo" | "clearlogo" => "clearlogo",
        _ => "unknown",
    }
}

/// `MapImage`: the cover type and the server's URL as the remote one.
fn images(v: &Value) -> Value {
    Value::Array(
        v.as_array()
            .into_iter()
            .flatten()
            .map(|i| {
                json!({
                    "coverType": cover_type(i["covertype"].as_str().unwrap_or("")),
                    "remoteUrl": i["url"],
                })
            })
            .collect(),
    )
}

/// `MapLink`.
fn links(v: &Value) -> Value {
    Value::Array(
        v.as_array()
            .into_iter()
            .flatten()
            .map(|l| json!({"url": l["target"], "name": l["type"]}))
            .collect(),
    )
}

/// `MapSecondaryTypes`, as the original stores them.
fn secondary_types(names: &[String]) -> Value {
    Value::Array(
        names
            .iter()
            .map(|n| {
                let lower = n.to_lowercase();
                let id = SECONDARY_TYPES
                    .iter()
                    .position(|t| t.to_lowercase() == lower)
                    .unwrap_or(0);
                json!({"id": id, "name": SECONDARY_TYPES[id]})
            })
            .collect(),
    )
}

/// An artist's metadata as `MapArtistMetadata` makes it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteMetadata {
    pub foreign_artist_id: String,
    pub old_foreign_artist_ids: Vec<String>,
    pub name: String,
    pub overview: Option<String>,
    pub disambiguation: Option<String>,
    pub artist_type: Option<String>,
    /// `ArtistStatusType`: 0 continuing, 1 ended, -1 deleted.
    pub status: i64,
    pub images: Value,
    pub links: Value,
    pub genres: Value,
    pub ratings: Value,
    pub aliases: Value,
}

pub fn map_metadata(r: &Value) -> RemoteMetadata {
    RemoteMetadata {
        foreign_artist_id: text(r, "id"),
        old_foreign_artist_ids: strings(r, "oldids"),
        name: text(r, "artistname"),
        overview: opt_text(r, "overview"),
        disambiguation: opt_text(r, "disambiguation"),
        artist_type: opt_text(r, "type"),
        status: i64::from(
            r["status"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case("ended")),
        ),
        images: images(&r["images"]),
        links: links(&r["links"]),
        genres: json!(strings(r, "genres")),
        ratings: ratings(&r["rating"]),
        aliases: json!(strings(r, "artistaliases")),
    }
}

/// A track as `MapTrack` makes it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteTrack {
    pub foreign_track_id: String,
    pub old_foreign_track_ids: Vec<String>,
    pub foreign_recording_id: String,
    pub old_foreign_recording_ids: Vec<String>,
    pub title: String,
    pub track_number: String,
    pub absolute_track_number: i64,
    pub duration: i64,
    pub medium_number: i64,
    pub artist_foreign_id: String,
}

/// A release as `MapRelease` makes it.
#[derive(Debug, Clone, PartialEq)]
pub struct RemoteRelease {
    pub foreign_release_id: String,
    pub old_foreign_release_ids: Vec<String>,
    pub title: String,
    pub status: String,
    pub label: Value,
    pub disambiguation: String,
    pub country: Value,
    pub release_date: Option<String>,
    pub media: Value,
    pub track_count: i64,
    pub duration: i64,
    pub monitored: bool,
    pub tracks: Vec<RemoteTrack>,
}

/// An album as `MapAlbum` makes it: from an artist's list (no releases)
/// or from `album/{id}` (with them).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RemoteAlbum {
    pub foreign_album_id: String,
    pub old_foreign_album_ids: Vec<String>,
    pub title: String,
    pub overview: Option<String>,
    pub disambiguation: Option<String>,
    pub release_date: Option<String>,
    pub images: Value,
    pub album_type: String,
    pub secondary_types: Value,
    pub ratings: Value,
    pub links: Value,
    pub genres: Value,
    pub clean_title: String,
    /// The artist it is credited to, when the resource names one.
    pub artist_foreign_id: String,
    pub releases: Vec<RemoteRelease>,
}

/// `MapRelease`.
fn map_release(r: &Value) -> RemoteRelease {
    let mut media: Vec<(i64, String, String)> = r["media"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|m| {
            (
                m["position"].as_i64().unwrap_or(0),
                text(m, "name"),
                text(m, "format"),
            )
        })
        .collect();
    let all_tracks: Vec<RemoteTrack> = r["tracks"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|t| RemoteTrack {
            foreign_track_id: text(t, "id"),
            old_foreign_track_ids: strings(t, "oldids"),
            foreign_recording_id: text(t, "recordingid"),
            old_foreign_recording_ids: strings(t, "oldrecordingids"),
            title: text(t, "trackname"),
            track_number: text(t, "tracknumber"),
            absolute_track_number: t["trackposition"].as_i64().unwrap_or(0),
            duration: t["durationms"].as_i64().unwrap_or(0),
            medium_number: t["mediumnumber"].as_i64().unwrap_or(0),
            artist_foreign_id: text(t, "artistid"),
        })
        .collect();
    if media.is_empty() {
        for t in &all_tracks {
            if !media.iter().any(|m| m.0 == t.medium_number) {
                media.push((t.medium_number, "Unknown".into(), "Unknown".into()));
            }
        }
    }
    let audio: Vec<i64> = media
        .iter()
        .filter(|m| !NON_AUDIO_MEDIA.contains(&m.2.as_str()))
        .map(|m| m.0)
        .collect();
    let tracks: Vec<RemoteTrack> = all_tracks
        .into_iter()
        .filter(|t| audio.contains(&t.medium_number) && !SKIPPED_TRACKS.contains(&t.title.as_str()))
        .collect();
    let used: Vec<i64> = tracks.iter().map(|t| t.medium_number).collect();
    media.retain(|m| used.contains(&m.0));
    RemoteRelease {
        foreign_release_id: text(r, "id"),
        old_foreign_release_ids: strings(r, "oldids"),
        title: text(r, "title"),
        status: text(r, "status"),
        label: json!(strings(r, "label")),
        disambiguation: text(r, "disambiguation"),
        country: json!(strings(r, "country")),
        release_date: date(&r["releasedate"]),
        media: Value::Array(
            media
                .iter()
                .map(|(n, name, format)| json!({"number": n, "name": name, "format": format}))
                .collect(),
        ),
        track_count: tracks.len() as i64,
        duration: tracks.iter().map(|t| t.duration).sum(),
        monitored: false,
        tracks,
    }
}

/// `MapAlbum`: the releases with at least one track, the first of the
/// longest monitored.
pub fn map_album(r: &Value) -> RemoteAlbum {
    let mut releases: Vec<RemoteRelease> = r["releases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(map_release)
        .filter(|x| x.track_count > 0)
        .collect();
    if let Some(max) = releases.iter().map(|x| x.track_count).max() {
        if let Some(first) = releases.iter_mut().find(|x| x.track_count == max) {
            first.monitored = true;
        }
    }
    let title = text(r, "title");
    RemoteAlbum {
        foreign_album_id: text(r, "id"),
        old_foreign_album_ids: strings(r, "oldids"),
        overview: opt_text(r, "overview"),
        disambiguation: opt_text(r, "disambiguation"),
        release_date: date(&r["releasedate"]),
        images: images(&r["images"]),
        album_type: text(r, "type"),
        secondary_types: secondary_types(&strings(r, "secondarytypes")),
        ratings: ratings(&r["rating"]),
        links: if r["links"].is_array() {
            links(&r["links"])
        } else {
            Value::Null
        },
        genres: json!(strings(r, "genres")),
        clean_title: super::parser::clean_artist_name(&title),
        title,
        artist_foreign_id: text(r, "artistid"),
        releases,
    }
}

/// `GetAlbumInfo`: the album and the metadata of every artist it credits.
pub fn map_album_info(r: &Value) -> (RemoteAlbum, Vec<RemoteMetadata>) {
    let artists = r["artists"]
        .as_array()
        .into_iter()
        .flatten()
        .map(map_metadata)
        .collect();
    (map_album(r), artists)
}

/// The names a metadata profile allows, of its three lists.
pub struct ProfileFilter {
    primary: Vec<&'static str>,
    secondary: Vec<&'static str>,
    statuses: Vec<&'static str>,
}

impl ProfileFilter {
    pub fn of(profile: &super::store::MetadataProfile) -> ProfileFilter {
        fn allowed(items: &Value, key: &str, names: &[&'static str]) -> Vec<&'static str> {
            items
                .as_array()
                .into_iter()
                .flatten()
                .filter(|i| i["allowed"].as_bool() == Some(true))
                .filter_map(|i| {
                    let id = match &i[key] {
                        Value::Number(n) => n.as_i64(),
                        Value::Object(o) => o.get("id").and_then(Value::as_i64),
                        Value::String(s) => names
                            .iter()
                            .position(|n| n.eq_ignore_ascii_case(s))
                            .map(|p| p as i64),
                        _ => None,
                    }?;
                    names.get(id as usize).copied()
                })
                .collect()
        }
        ProfileFilter {
            primary: allowed(&profile.primary_album_types, "primaryAlbumType", PRIMARY_TYPES),
            secondary: allowed(
                &profile.secondary_album_types,
                "secondaryAlbumType",
                SECONDARY_TYPES,
            ),
            statuses: allowed(&profile.release_statuses, "releaseStatus", RELEASE_STATUSES),
        }
    }

    /// `FilterAlbums`' rule for one album of an artist's list.
    pub fn allows(&self, album: &Value) -> bool {
        let secondary = strings(album, "secondarytypes");
        let statuses = strings(album, "releasestatuses");
        self.primary.contains(&album["type"].as_str().unwrap_or(""))
            && ((secondary.is_empty() && self.secondary.contains(&"Studio"))
                || secondary.iter().any(|s| self.secondary.contains(&s.as_str())))
            && statuses.iter().any(|s| self.statuses.contains(&s.as_str()))
    }
}

/// `GetArtistInfo`: the artist's metadata and its albums the profile
/// allows, as summaries (no releases).
pub fn map_artist_info(r: &Value, filter: &ProfileFilter) -> (RemoteMetadata, Vec<RemoteAlbum>) {
    let albums = r["albums"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| filter.allows(a))
        .map(map_album)
        .collect();
    (map_metadata(r), albums)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_release_keeps_its_audio_media_and_tracks() {
        let r = json!({
            "id": "r1", "title": "T", "status": "Official",
            "media": [{"position": 1, "name": "", "format": "CD"}, {"position": 2, "name": "", "format": "DVD"}],
            "tracks": [
                {"id": "t1", "trackname": "One", "mediumnumber": 1, "trackposition": 1, "durationms": 1000, "artistid": "a"},
                {"id": "t2", "trackname": "[data track]", "mediumnumber": 1, "trackposition": 2, "durationms": 5, "artistid": "a"},
                {"id": "t3", "trackname": "Video", "mediumnumber": 2, "trackposition": 1, "durationms": 9, "artistid": "a"}
            ]
        });
        let release = map_release(&r);
        assert_eq!(release.track_count, 1);
        assert_eq!(release.duration, 1000);
        assert_eq!(release.media, json!([{"number": 1, "name": "", "format": "CD"}]));
    }

    #[test]
    fn the_standard_profile_keeps_studio_albums_and_compilations() {
        let profile = super::super::store::MetadataProfile {
            id: 1,
            name: "Standard".into(),
            primary_album_types: json!([{"primaryAlbumType": 0, "allowed": true}, {"primaryAlbumType": 2, "allowed": false}]),
            secondary_album_types: json!([{"secondaryAlbumType": 0, "allowed": true}, {"secondaryAlbumType": 1, "allowed": true}]),
            release_statuses: json!([{"releaseStatus": 0, "allowed": true}]),
        };
        let f = ProfileFilter::of(&profile);
        let album = |kind: &str, secondary: Value| json!({"type": kind, "secondarytypes": secondary, "releasestatuses": ["Official"]});
        assert!(f.allows(&album("Album", json!([]))));
        assert!(f.allows(&album("Album", json!(["Compilation"]))));
        assert!(!f.allows(&album("Album", json!(["Live"]))));
        assert!(!f.allows(&album("Single", json!([]))));
    }
}
