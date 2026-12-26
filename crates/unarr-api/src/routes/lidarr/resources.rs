//! Lidarr's resources, built per request from the rows of
//! [`unarr_core::music::store`] as the original's mappers build them
//! (`ArtistResource`, `AlbumResource`, `AlbumReleaseResource`,
//! `TrackResource`, `TrackFileResource` and their statistics). The
//! original's serializer leaves out what is null, but `nextAlbum` and
//! `lastAlbum`, and writes every date without its fraction of a second.

use std::collections::HashMap;
use std::path::Path;

use serde_json::{json, Map, Value};
use unarr_core::music::quality;
use unarr_core::music::store::{Album, AlbumRelease, Artist, Statistics, Track, TrackFile};

/// An object of `(key, value)` pairs, the null values left out.
pub fn object(pairs: Vec<(&str, Value)>) -> Value {
    let mut out = Map::new();
    for (k, v) in pairs {
        if !v.is_null() {
            out.insert(k.to_string(), v);
        }
    }
    Value::Object(out)
}

/// A stored timestamp as the original writes it: `yyyy-MM-ddTHH:mm:ssZ`.
pub fn date(stored: Option<&str>) -> Value {
    match stored.and_then(unarr_core::time::parse_utc) {
        Some(t) => json!(unarr_core::time::format_utc(t)),
        None => Value::Null,
    }
}

/// A text column: null when absent.
pub fn text(v: &Option<String>) -> Value {
    v.as_ref().map_or(Value::Null, |s| json!(s))
}

/// `ArtistStatusType`.
fn artist_status(v: i64) -> &'static str {
    match v {
        1 => "ended",
        -1 => "deleted",
        _ => "continuing",
    }
}

/// `NewItemMonitorTypes`.
pub fn new_item_monitor(v: i64) -> &'static str {
    match v {
        1 => "none",
        2 => "new",
        _ => "all",
    }
}

pub use unarr_core::music::manage::monitor_type_of as monitor_type;

const COVER_TYPES: &[&str] = &[
    "unknown",
    "poster",
    "banner",
    "fanart",
    "screenshot",
    "headshot",
    "cover",
    "disc",
    "logo",
    "clearlogo",
];

/// A stored cover type, a name or the number of `MediaCoverTypes`.
fn cover_type(v: &Value) -> String {
    match v {
        Value::Number(n) => COVER_TYPES
            .get(n.as_u64().unwrap_or(0) as usize)
            .copied()
            .unwrap_or("unknown")
            .to_string(),
        Value::String(s) => {
            let mut c = s.chars();
            c.next()
                .map(|f| f.to_ascii_lowercase().to_string() + c.as_str())
                .unwrap_or_default()
        }
        _ => "unknown".into(),
    }
}

/// `MediaCover.Extension`: set from the remote URL alone (its setter is
/// private, so a stored `extension` is not read back).
fn extension_of(image: &Value) -> Option<String> {
    let url = image["remoteUrl"].as_str()?;
    let name = url.rsplit('/').next().unwrap_or("");
    let name = name.split(['?', '#']).next().unwrap_or("");
    name.rfind('.').map(|at| name[at..].to_string())
}

/// The images as stored, their nulls left out: what a nested resource
/// shows.
pub fn raw_images(images: &Value) -> Value {
    let list = images.as_array().cloned().unwrap_or_default();
    Value::Array(
        list.iter()
            .map(|i| {
                object(vec![
                    ("coverType", json!(cover_type(&i["coverType"]))),
                    ("url", i["url"].clone()),
                    ("remoteUrl", i["remoteUrl"].clone()),
                    ("extension", extension_of(i).map_or(Value::Null, |e| json!(e))),
                ])
            })
            .collect(),
    )
}

/// .NET ticks of a file's last write, for `?lastWrite=`.
fn last_write_ticks(path: &Path) -> Option<i64> {
    let modified = std::fs::metadata(path).ok()?.modified().ok()?;
    let since = modified.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(621_355_968_000_000_000 + (since.as_nanos() / 100) as i64)
}

/// The images as `MediaCoverService.ConvertToLocalUrls` maps them: each
/// known cover to `{url_base}/MediaCover/{folder}/{type}{ext}`, with
/// `?lastWrite=` when the file is in `covers/{folder}`. `folder` is the
/// artist's id, or `Albums/{id}` for an album.
pub fn local_images(images: &Value, url_base: &str, covers: &Path, folder: &str) -> Value {
    let mut list = images.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        list = cached_covers(&covers.join(folder));
    }
    Value::Array(
        list.iter()
            .map(|i| {
                let kind = cover_type(&i["coverType"]);
                if kind == "unknown" {
                    return object(vec![
                        ("coverType", json!(kind)),
                        ("url", i["url"].clone()),
                        ("remoteUrl", i["remoteUrl"].clone()),
                        ("extension", i["extension"].clone()),
                    ]);
                }
                let extension = extension_of(i).unwrap_or_default();
                let ext = if kind == "clearlogo" {
                    ".png".to_string()
                } else {
                    extension.clone()
                };
                let file = format!("{kind}{ext}");
                let mut url = format!("{url_base}/MediaCover/{folder}/{file}");
                if let Some(ticks) = last_write_ticks(&covers.join(folder).join(&file)) {
                    url.push_str(&format!("?lastWrite={ticks}"));
                }
                object(vec![
                    ("coverType", json!(kind)),
                    ("url", json!(url)),
                    ("remoteUrl", i["remoteUrl"].clone()),
                    (
                        "extension",
                        if extension.is_empty() {
                            Value::Null
                        } else {
                            json!(extension)
                        },
                    ),
                ])
            })
            .collect(),
    )
}

/// `PopulateCoverWithCache`: an entity that lists no image shows the
/// covers its folder holds (not the thumbnails), in the folder's order,
/// each with its file as the remote URL.
fn cached_covers(folder: &Path) -> Vec<Value> {
    let Ok(entries) = std::fs::read_dir(folder) else {
        return Vec::new();
    };
    let mut out: Vec<Value> = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if !path.is_file() {
            continue;
        }
        let stem = path
            .file_stem()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default();
        if stem.contains('-') {
            continue;
        }
        let Some(kind) = COVER_TYPES.iter().find(|t| t.eq_ignore_ascii_case(&stem)) else {
            continue;
        };
        if out.iter().any(|i| i["coverType"] == *kind) {
            continue;
        }
        out.push(json!({"coverType": kind, "remoteUrl": path.to_string_lossy()}));
    }
    out
}

/// `percentOfTracks`: `TrackFileCount / (decimal)TrackCount * 100` as .NET
/// decimals compute and write it (`100`, `50.0`, `33.333…330`): an
/// integer when the quotient is, else a number of its scale.
pub fn percent(files: i64, tracks: i64) -> Value {
    if tracks <= 0 {
        return json!(0);
    }
    let (files, tracks) = (files.max(0) as u128, tracks as u128);
    // The quotient: exact at the smallest scale that holds it, else 28
    // decimals rounded half to even.
    let mut scale = 0u32;
    let mut mantissa = None;
    while scale <= 28 {
        let n = files * 10u128.pow(scale);
        if n.is_multiple_of(tracks) {
            mantissa = Some(n / tracks);
            break;
        }
        scale += 1;
    }
    let (mut m, mut s) = match mantissa {
        Some(m) => (m, scale),
        None => {
            let n = files * 10u128.pow(28);
            let (q, r) = (n / tracks, n % tracks);
            let up = r * 2 > tracks || (r * 2 == tracks && q % 2 == 1);
            (q + u128::from(up), 28)
        }
    };
    // Times 100, kept within 96 bits by dropping decimals.
    m *= 100;
    while m >= 1u128 << 96 && s > 0 {
        let (q, r) = (m / 10, m % 10);
        m = q + u128::from(r > 5 || (r == 5 && q % 2 == 1));
        s -= 1;
    }
    if s == 0 {
        return json!(m as u64);
    }
    let digits = format!("{:0>width$}", m, width = s as usize + 1);
    let (int, frac) = digits.split_at(digits.len() - s as usize);
    // Rust's own parse rounds correctly; serde_json's, without its
    // `float_roundtrip` feature, can miss the nearest double by one.
    format!("{int}.{frac}")
        .parse::<f64>()
        .map_or(json!(0), |f| json!(f))
}

pub fn statistics(s: &Statistics, with_album_count: bool) -> Value {
    let mut pairs = Vec::new();
    if with_album_count {
        pairs.push(("albumCount", json!(s.album_count)));
    }
    pairs.extend([
        ("trackFileCount", json!(s.track_file_count)),
        ("trackCount", json!(s.track_count)),
        ("totalTrackCount", json!(s.total_track_count)),
        ("sizeOnDisk", json!(s.size_on_disk)),
        ("percentOfTracks", percent(s.track_file_count, s.track_count)),
    ]);
    object(pairs)
}

/// An artist as `ToResource` maps it, with no statistics, no root folder,
/// no next or last album and its images as stored: what a nested artist
/// shows.
pub fn artist_plain(a: &Artist) -> Map<String, Value> {
    let m = &a.metadata;
    let Value::Object(out) = object(vec![
        ("status", json!(artist_status(m.status))),
        ("ended", json!(m.status == 1)),
        ("artistName", json!(m.name)),
        ("foreignArtistId", json!(m.foreign_artist_id)),
        ("tadbId", json!(0)),
        ("discogsId", json!(0)),
        ("overview", text(&m.overview)),
        ("artistType", text(&m.artist_type)),
        ("disambiguation", text(&m.disambiguation)),
        ("links", m.links.clone()),
        ("images", raw_images(&m.images)),
        ("path", json!(a.path)),
        ("qualityProfileId", json!(a.quality_profile_id)),
        ("metadataProfileId", json!(a.metadata_profile_id)),
        ("monitored", json!(a.monitored)),
        ("monitorNewItems", json!(new_item_monitor(a.monitor_new_items))),
        ("genres", m.genres.clone()),
        ("cleanName", json!(a.clean_name)),
        ("sortName", text(&a.sort_name)),
        ("tags", json!(a.tags)),
        ("added", date(a.added.as_deref())),
        ("addOptions", a.add_options.clone()),
        ("ratings", m.ratings.clone()),
        ("id", json!(a.id)),
    ]) else {
        unreachable!()
    };
    let mut out = out;
    out.insert("nextAlbum".into(), Value::Null);
    out.insert("lastAlbum".into(), Value::Null);
    out
}

/// `AlbumReleaseResource.Format`: the media by number, grouped by format
/// in the order met, `2xCD` for two of one.
fn release_format(media: &Value) -> String {
    let mut media: Vec<&Value> = media.as_array().map(|m| m.iter().collect()).unwrap_or_default();
    media.sort_by_key(|m| m["number"].as_i64().unwrap_or(0));
    let mut groups: Vec<(String, usize)> = Vec::new();
    for m in media {
        let format = m["format"].as_str().unwrap_or("").to_string();
        match groups.iter_mut().find(|(f, _)| *f == format) {
            Some(g) => g.1 += 1,
            None => groups.push((format, 1)),
        }
    }
    groups
        .into_iter()
        .map(|(f, n)| if n == 1 { f } else { format!("{n}x{f}") })
        .collect::<Vec<_>>()
        .join(", ")
}

fn media(media: &Value) -> Value {
    Value::Array(
        media
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|m| {
                        object(vec![
                            ("mediumNumber", json!(m["number"].as_i64().unwrap_or(0))),
                            ("mediumName", m["name"].clone()),
                            ("mediumFormat", m["format"].clone()),
                        ])
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

fn medium_count(media: &Value) -> usize {
    media
        .as_array()
        .map(|l| l.iter().filter(|m| m["number"].as_i64().unwrap_or(0) > 0).count())
        .unwrap_or(0)
}

pub fn release_resource(r: &AlbumRelease) -> Value {
    object(vec![
        ("id", json!(r.id)),
        ("albumId", json!(r.album_id)),
        ("foreignReleaseId", json!(r.foreign_release_id)),
        ("title", json!(r.title)),
        ("status", json!(r.status)),
        ("duration", json!(r.duration)),
        ("trackCount", json!(r.track_count)),
        ("mediumCount", json!(medium_count(&r.media))),
        ("media", media(&r.media)),
        ("disambiguation", text(&r.disambiguation)),
        ("country", r.country.clone()),
        ("label", r.label.clone()),
        ("format", json!(release_format(&r.media))),
        ("monitored", json!(r.monitored)),
    ])
}

/// The secondary types' names (`SecondaryAlbumType`): stored as names, or
/// as numbers in older rows.
fn secondary_types(v: &Value) -> Value {
    const NAMES: &[&str] = &[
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
    Value::Array(
        v.as_array()
            .map(|l| {
                l.iter()
                    .map(|t| match t {
                        Value::Number(n) => json!(NAMES
                            .get(n.as_u64().unwrap_or(0) as usize)
                            .copied()
                            .unwrap_or("Studio")),
                        Value::Object(o) => o.get("name").cloned().unwrap_or(Value::Null),
                        other => other.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

/// What an album resource needs besides its row.
pub struct AlbumContext<'a> {
    pub releases: &'a [AlbumRelease],
    pub artist: Option<&'a Artist>,
    /// The album's statistics, for a top-level resource.
    pub statistics: Option<Option<&'a Statistics>>,
    /// Where its covers are, for a top-level resource: (url base, covers).
    pub covers: Option<(&'a str, &'a Path)>,
}

/// An album as `AlbumResource.ToResource` and the controller map it.
pub fn album_resource(b: &Album, cx: &AlbumContext) -> Value {
    let monitored: Vec<&AlbumRelease> = cx.releases.iter().filter(|r| r.monitored).collect();
    let selected = (monitored.len() == 1).then(|| monitored[0]);
    let images = match cx.covers {
        Some((base, covers)) => local_images(&b.images, base, covers, &format!("Albums/{}", b.id)),
        None => raw_images(&b.images),
    };
    let media_value = selected.map(|r| media(&r.media)).unwrap_or(json!([]));
    let mut pairs = vec![
        ("title", json!(b.title)),
        ("disambiguation", text(&b.disambiguation)),
        ("overview", text(&b.overview)),
        ("artistId", json!(b.artist_id)),
        ("foreignAlbumId", json!(b.foreign_album_id)),
        ("monitored", json!(b.monitored)),
        ("anyReleaseOk", json!(b.any_release_ok)),
        ("profileId", json!(b.profile_id)),
        ("duration", json!(selected.map_or(0, |r| r.duration))),
        ("albumType", json!(b.album_type)),
        ("secondaryTypes", secondary_types(&b.secondary_types)),
        ("ratings", b.ratings.clone()),
        ("releaseDate", date(b.release_date.as_deref())),
        (
            "releases",
            Value::Array(cx.releases.iter().map(release_resource).collect()),
        ),
        ("genres", b.genres.clone()),
        (
            "mediumCount",
            json!(selected.map_or(0, |r| medium_count(&r.media))),
        ),
        ("media", media_value),
        (
            "artist",
            cx.artist.map_or(Value::Null, |a| Value::Object(artist_plain(a))),
        ),
        ("images", images),
        ("links", b.links.clone()),
        ("lastSearchTime", date(b.last_search_time.as_deref())),
        ("id", json!(b.id)),
    ];
    if let Some(Some(stats)) = cx.statistics {
        pairs.push(("statistics", statistics(stats, false)));
    }
    object(pairs)
}

/// The releases of these albums, grouped by album.
pub fn releases_by_album(releases: Vec<AlbumRelease>) -> HashMap<i64, Vec<AlbumRelease>> {
    let mut out: HashMap<i64, Vec<AlbumRelease>> = HashMap::new();
    for r in releases {
        out.entry(r.album_id).or_default().push(r);
    }
    out
}

/// A track as the list shows it (no file, no artist).
pub fn track_resource(t: &Track, artist_id: i64) -> Map<String, Value> {
    let Value::Object(out) = object(vec![
        ("artistId", json!(artist_id)),
        ("foreignTrackId", json!(t.foreign_track_id)),
        ("foreignRecordingId", json!(t.foreign_recording_id)),
        ("trackFileId", json!(t.track_file_id)),
        ("albumId", json!(t.album_id)),
        ("explicit", json!(t.explicit)),
        ("absoluteTrackNumber", json!(t.absolute_track_number)),
        ("trackNumber", text(&t.track_number)),
        ("title", text(&t.title)),
        ("duration", json!(t.duration)),
        ("mediumNumber", json!(t.medium_number)),
        ("hasFile", json!(t.track_file_id > 0)),
        ("ratings", t.ratings.clone()),
        ("id", json!(t.id)),
    ]) else {
        unreachable!()
    };
    out
}

/// The quality model as the resources write it, the quality named.
pub fn quality_resource(stored: &Value) -> Value {
    let id = match &stored["quality"] {
        Value::Object(q) => q.get("id").and_then(Value::as_i64).unwrap_or(0),
        v => v.as_i64().unwrap_or(0),
    };
    let revision = &stored["revision"];
    json!({
        "quality": quality::resource(id),
        "revision": {
            "version": revision["version"].as_i64().unwrap_or(1),
            "real": revision["real"].as_i64().unwrap_or(0),
            "isRepack": revision["isRepack"].as_bool().unwrap_or(false),
        }
    })
}

/// The quality id of a stored quality model.
pub fn quality_id(stored: &Value) -> i64 {
    match &stored["quality"] {
        Value::Object(q) => q.get("id").and_then(Value::as_i64).unwrap_or(0),
        v => v.as_i64().unwrap_or(0),
    }
}

/// `MediaInfoResource`: what the tags' audio properties said.
fn media_info(stored: &Value) -> Value {
    if !stored.is_object() {
        return Value::Null;
    }
    let codec = quality::format_audio_codec(stored["audioFormat"].as_str().unwrap_or(""));
    let bits = stored["audioBits"].as_i64().unwrap_or(0);
    let rate = stored["audioSampleRate"].as_i64().unwrap_or(0);
    let khz = {
        let tenths = (rate * 10 + 500) / 1000;
        if tenths % 10 == 0 {
            format!("{}kHz", tenths / 10)
        } else {
            format!("{}.{}kHz", tenths / 10, tenths % 10)
        }
    };
    object(vec![
        (
            "audioChannels",
            json!(stored["audioChannels"].as_i64().unwrap_or(0)),
        ),
        (
            "audioBitRate",
            json!(format!("{} kbps", stored["audioBitrate"].as_i64().unwrap_or(0))),
        ),
        ("audioCodec", json!(codec)),
        (
            "audioBits",
            json!(if bits == 0 {
                String::new()
            } else {
                format!("{bits}bit")
            }),
        ),
        ("audioSampleRate", json!(khz)),
    ])
}

/// The quality's weight as `TrackFileResource` gives it: the default
/// definition's weight, then the revision.
fn quality_weight(stored: &Value) -> i64 {
    let q = quality::by_id(quality_id(stored));
    let revision = &stored["revision"];
    q.weight + revision["real"].as_i64().unwrap_or(0) * 10 + revision["version"].as_i64().unwrap_or(1)
}

/// A track file; `artist` is the artist context (`ToResource(artist, …)`),
/// with whether its quality is below the profile's cutoff.
pub fn track_file_resource(f: &TrackFile, artist: Option<(i64, bool)>) -> Value {
    let mut pairs = vec![
        ("artistId", json!(artist.map_or(0, |(id, _)| id))),
        ("albumId", json!(f.album_id)),
        ("path", json!(f.path)),
        ("size", json!(f.size)),
        ("dateAdded", date(Some(&f.date_added))),
        ("sceneName", text(&f.scene_name)),
        ("releaseGroup", text(&f.release_group)),
        ("quality", quality_resource(&f.quality)),
        ("qualityWeight", json!(quality_weight(&f.quality))),
        ("customFormatScore", json!(0)),
        ("mediaInfo", media_info(&f.media_info)),
        (
            "qualityCutoffNotMet",
            json!(artist.is_some_and(|(_, below)| below)),
        ),
        ("id", json!(f.id)),
    ];
    if artist.is_some() {
        pairs.push(("customFormats", json!([])));
        pairs.push(("indexerFlags", json!(f.indexer_flags)));
    }
    object(pairs)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_percentage_is_a_net_decimal() {
        assert_eq!(percent(3, 3), json!(100));
        assert_eq!(percent(3, 6), json!(50.0));
        assert_eq!(percent(0, 3), json!(0));
        assert_eq!(percent(0, 0), json!(0));
        assert_eq!(percent(1, 4), json!(25.0));
        let third: Value = serde_json::from_str("33.333333333333333333333333330").unwrap();
        assert_eq!(percent(1, 3), third);
        let two: Value = serde_json::from_str("66.666666666666666666666666670").unwrap();
        assert_eq!(percent(2, 3), two);
    }

    #[test]
    fn a_release_names_its_media() {
        let media = json!([{"number": 2, "format": "CD"}, {"number": 1, "format": "CD"}, {"number": 3, "format": "Vinyl"}]);
        assert_eq!(release_format(&media), "2xCD, Vinyl");
    }

    #[test]
    fn the_media_info_is_the_tags() {
        let info = media_info(
            &json!({"audioFormat": "FLAC", "audioBitrate": 900, "audioChannels": 2,
            "audioBits": 16, "audioSampleRate": 44100}),
        );
        assert_eq!(
            info,
            json!({"audioChannels": 2, "audioBitRate": "900 kbps", "audioCodec": "FLAC", "audioBits": "16bit",
                "audioSampleRate": "44.1kHz"})
        );
    }
}
