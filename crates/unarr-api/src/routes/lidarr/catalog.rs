//! Lidarr's settings lists and profiles: quality definitions and profiles
//! on the audio qualities, metadata profiles, delay profiles with their
//! protocol items, root folders with their defaults, the import lists'
//! exclusions, the tags' details, languages and indexer flags.

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use unarr_core::model::{ProfileItem, ProviderKind, QualityProfile};
use unarr_core::music::{quality, store as music};
use unarr_core::store;

use super::resources::{monitor_type, new_item_monitor, object};
use crate::error::{ApiError, ApiResult};
use crate::state::AppState;

fn not_found(entity: &str, id: i64) -> ApiError {
    ApiError::ModelNotFound(format!("{entity} with ID {id} does not exist"))
}

/// A stored size: an integer when it is one, as .NET writes a whole
/// `double`; null when absent.
fn size(v: Option<f64>) -> Value {
    match v {
        None => Value::Null,
        Some(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
        Some(n) => json!(n),
    }
}

/// `GET /qualitydefinition`: by weight, as `QualityDefinitionService`
/// orders them.
pub async fn quality_definitions(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let mut all = state
        .db()
        .call(|c| store::catalog::list_quality_definitions(c))
        .await?;
    all.sort_by_key(|d| (quality::by_id(d.quality_id).weight, d.id));
    Ok(Json(all.iter().map(definition).collect()))
}

fn definition(d: &unarr_core::model::QualityDefinition) -> Value {
    object(vec![
        ("quality", quality::resource(d.quality_id)),
        ("title", json!(d.title)),
        ("weight", json!(quality::by_id(d.quality_id).weight)),
        ("minSize", size(d.min_size)),
        ("maxSize", size(d.max_size)),
        ("preferredSize", size(d.preferred_size)),
        ("id", json!(d.id)),
    ])
}

/// `GET /qualitydefinition/{id}`: an unknown id is the original's 500.
pub async fn quality_definition(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let all = state
        .db()
        .call(|c| store::catalog::list_quality_definitions(c))
        .await?;
    all.iter()
        .find(|d| d.id == id)
        .map(|d| Json(definition(d)))
        .ok_or_else(|| ApiError::ServerMessage("Sequence contains no matching element".into()))
}

fn profile_item(item: &ProfileItem) -> Value {
    object(vec![
        ("name", item.name.as_ref().map_or(Value::Null, |n| json!(n))),
        ("quality", item.quality.map_or(Value::Null, quality::resource)),
        (
            "items",
            Value::Array(item.items.iter().map(profile_item).collect()),
        ),
        ("allowed", json!(item.allowed)),
        (
            "id",
            item.id.filter(|id| *id != 0).map_or(Value::Null, |id| json!(id)),
        ),
    ])
}

fn quality_profile_resource(p: &QualityProfile, formats: &[unarr_core::model::CustomFormat]) -> Value {
    // `formatItems`: every custom format, with the profile's score or 0.
    let format_items: Vec<Value> = formats
        .iter()
        .map(|f| {
            let score = p
                .format_items
                .iter()
                .find(|i| i.format == f.id)
                .map_or(0, |i| i.score);
            json!({"format": f.id, "name": f.name, "score": score})
        })
        .collect();
    object(vec![
        ("name", json!(p.name)),
        ("upgradeAllowed", json!(p.upgrade_allowed)),
        ("cutoff", json!(p.cutoff)),
        ("items", Value::Array(p.items.iter().map(profile_item).collect())),
        ("minFormatScore", json!(p.min_format_score)),
        ("cutoffFormatScore", json!(p.cutoff_format_score)),
        ("formatItems", Value::Array(format_items)),
        ("id", json!(p.id)),
    ])
}

pub async fn quality_profiles(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let (profiles, formats) = state
        .db()
        .call(|c| {
            Ok((
                store::catalog::list_quality_profiles(c)?,
                store::catalog::list_custom_formats(c)?,
            ))
        })
        .await?;
    Ok(Json(
        profiles
            .iter()
            .map(|p| quality_profile_resource(p, &formats))
            .collect(),
    ))
}

pub async fn quality_profile(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let (profiles, formats) = state
        .db()
        .call(|c| {
            Ok((
                store::catalog::list_quality_profiles(c)?,
                store::catalog::list_custom_formats(c)?,
            ))
        })
        .await?;
    profiles
        .iter()
        .find(|p| p.id == id)
        .map(|p| Json(quality_profile_resource(p, &formats)))
        .ok_or_else(|| not_found("QualityProfile", id))
}

/// `GET /qualityprofile/schema`, as recorded from the original.
pub async fn quality_profile_schema() -> Json<Value> {
    Json(
        serde_json::from_str(include_str!("../../../schemas/lidarr/qualityprofile-schema.json"))
            .unwrap_or(Value::Null),
    )
}

const PRIMARY: &[&str] = &["Album", "EP", "Single", "Broadcast", "Other"];
const SECONDARY: &[&str] = &[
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
const STATUSES: &[&str] = &["Official", "Promotion", "Bootleg", "Pseudo-Release"];

/// A stored item's value: its number, or its name among `names`.
fn item_id(v: &Value, names: &[&str]) -> i64 {
    match v {
        Value::Number(n) => n.as_i64().unwrap_or(0),
        Value::String(s) => names
            .iter()
            .position(|n| n.eq_ignore_ascii_case(s) || n.replace(['-', '/', ' '], "").eq_ignore_ascii_case(s))
            .unwrap_or(0) as i64,
        Value::Object(o) => o.get("id").and_then(Value::as_i64).unwrap_or(0),
        _ => 0,
    }
}

fn profile_items(stored: &Value, key: &str, out_key: &str, names: &[&str]) -> Value {
    Value::Array(
        stored
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .map(|i| {
                        let id = item_id(&i[key], names);
                        json!({
                            out_key: {"id": id, "name": names.get(id as usize).copied().unwrap_or("")},
                            "allowed": i["allowed"].as_bool().unwrap_or(false),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default(),
    )
}

fn metadata_profile(p: &music::MetadataProfile) -> Value {
    json!({
        "name": p.name,
        "primaryAlbumTypes": profile_items(&p.primary_album_types, "primaryAlbumType", "albumType", PRIMARY),
        "secondaryAlbumTypes": profile_items(&p.secondary_album_types, "secondaryAlbumType", "albumType", SECONDARY),
        "releaseStatuses": profile_items(&p.release_statuses, "releaseStatus", "releaseStatus", STATUSES),
        "id": p.id,
    })
}

pub async fn metadata_profiles(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let all = state.db().call(|c| music::list_metadata_profiles(c)).await?;
    Ok(Json(all.iter().map(metadata_profile).collect()))
}

pub async fn metadata_profile_one(
    State(state): State<AppState>,
    Path(id): Path<i64>,
) -> ApiResult<Json<Value>> {
    let all = state.db().call(|c| music::list_metadata_profiles(c)).await?;
    all.iter()
        .find(|p| p.id == id)
        .map(|p| Json(metadata_profile(p)))
        .ok_or_else(|| not_found("MetadataProfile", id))
}

/// `GET /metadataprofile/schema`, as recorded from the original.
pub async fn metadata_profile_schema() -> Json<Value> {
    Json(
        serde_json::from_str(include_str!(
            "../../../schemas/lidarr/metadataprofile-schema.json"
        ))
        .unwrap_or(Value::Null),
    )
}

fn exclusion(e: &music::ImportListExclusion) -> Value {
    json!({"foreignId": e.foreign_id, "artistName": e.name, "id": e.id})
}

pub async fn exclusions(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let all = state.db().call(|c| music::list_import_list_exclusions(c)).await?;
    Ok(Json(all.iter().map(exclusion).collect()))
}

pub async fn exclusion_one(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let all = state.db().call(|c| music::list_import_list_exclusions(c)).await?;
    all.iter()
        .find(|e| e.id == id)
        .map(|e| Json(exclusion(e)))
        .ok_or_else(|| not_found("ImportListExclusion", id))
}

/// Lidarr's delay profiles: their name and their protocols as items.
fn delay_profiles_rows(conn: &rusqlite::Connection) -> anyhow::Result<Vec<Value>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, items, bypass_if_highest_quality, bypass_if_above_custom_format_score,
            minimum_custom_format_score, sort_order, tags FROM delay_profiles ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        let items: String = r.get(2)?;
        let tags: String = r.get(7)?;
        let mut items: Value = serde_json::from_str(&items).unwrap_or(json!([]));
        // `AddMissingItems`: a protocol the row does not name is appended.
        if let Value::Array(list) = &mut items {
            for (name, protocol) in [
                ("Usenet", "UsenetDownloadProtocol"),
                ("Torrent", "TorrentDownloadProtocol"),
            ] {
                if !list.iter().any(|i| i["protocol"] == protocol) {
                    list.push(json!({"name": name, "protocol": protocol, "allowed": false, "delay": 0}));
                }
            }
        }
        Ok(object(vec![
            (
                "name",
                r.get::<_, Option<String>>(1)?.map_or(Value::Null, |n| json!(n)),
            ),
            ("items", items),
            ("bypassIfHighestQuality", json!(r.get::<_, bool>(3)?)),
            ("bypassIfAboveCustomFormatScore", json!(r.get::<_, bool>(4)?)),
            ("minimumCustomFormatScore", json!(r.get::<_, i64>(5)?)),
            ("order", json!(r.get::<_, i64>(6)?)),
            ("tags", serde_json::from_str::<Value>(&tags).unwrap_or(json!([]))),
            ("id", json!(r.get::<_, i64>(0)?)),
        ]))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub async fn delay_profiles(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(state.db().call(|c| delay_profiles_rows(c)).await?))
}

pub async fn delay_profile(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let all = state.db().call(|c| delay_profiles_rows(c)).await?;
    all.into_iter()
        .find(|p| p["id"] == id)
        .map(Json)
        .ok_or_else(|| not_found("DelayProfile", id))
}

/// Lidarr's root folders, with their defaults and their disk's space.
fn root_folder_rows(conn: &rusqlite::Connection) -> anyhow::Result<Vec<(i64, Value)>> {
    let mut stmt = conn.prepare(
        "SELECT id, name, path, default_metadata_profile_id, default_quality_profile_id, default_monitor_option,
            default_new_item_monitor_option, default_tags FROM root_folders ORDER BY id",
    )?;
    let rows = stmt.query_map([], |r| {
        let path: String = r.get(2)?;
        let tags: String = r.get(7)?;
        let mut pairs = vec![
            (
                "name",
                r.get::<_, Option<String>>(1)?.map_or(Value::Null, |n| json!(n)),
            ),
            ("path", json!(path)),
            ("defaultMetadataProfileId", json!(r.get::<_, i64>(3)?)),
            ("defaultQualityProfileId", json!(r.get::<_, i64>(4)?)),
            ("defaultMonitorOption", json!(monitor_type(r.get(5)?))),
            ("defaultNewItemMonitorOption", json!(new_item_monitor(r.get(6)?))),
            (
                "defaultTags",
                serde_json::from_str::<Value>(&tags).unwrap_or(json!([])),
            ),
            ("id", json!(r.get::<_, i64>(0)?)),
        ];
        let space = std::path::Path::new(&path)
            .is_dir()
            .then(|| unarr_core::fs::disk_space(std::path::Path::new(&path)))
            .flatten();
        pairs.push(("accessible", json!(space.is_some())));
        if let Some((free, total)) = space {
            pairs.push(("freeSpace", json!(free)));
            pairs.push(("totalSpace", json!(total)));
        }
        Ok((r.get::<_, i64>(0)?, object(pairs)))
    })?;
    Ok(rows.collect::<Result<_, _>>()?)
}

pub async fn root_folders(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    let rows = state.db().call(|c| root_folder_rows(c)).await?;
    Ok(Json(rows.into_iter().map(|(_, v)| v).collect()))
}

pub async fn root_folder(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    let rows = state.db().call(|c| root_folder_rows(c)).await?;
    rows.into_iter()
        .find(|(rid, _)| *rid == id)
        .map(|(_, v)| Json(v))
        .ok_or_else(|| not_found("RootFolder", id))
}

/// `TagDetailsResource`, with the artists in place of the series.
async fn tag_details_all(state: &AppState) -> anyhow::Result<Vec<Value>> {
    state
        .db()
        .call(|conn| {
            let tags = store::catalog::list_tags(conn)?;
            let artists = music::list_artists(conn)?;
            let delay = store::providers::list_delay_profiles(conn)?;
            let release = store::providers::list_release_profiles(conn)?;
            let auto = store::providers::list_auto_tagging(conn)?;
            let providers = |kind| store::providers::list_providers(conn, kind);
            let indexers = providers(ProviderKind::Indexer)?;
            let clients = providers(ProviderKind::DownloadClient)?;
            let notifications = providers(ProviderKind::Notification)?;
            let lists = providers(ProviderKind::ImportList)?;
            let with = |ids: Vec<(i64, &Vec<i64>)>, tag: i64| -> Vec<i64> {
                ids.into_iter().filter(|(_, t)| t.contains(&tag)).map(|(id, _)| id).collect()
            };
            Ok(tags
                .iter()
                .map(|t| {
                    let auto_ids: Vec<i64> = auto
                        .iter()
                        .filter(|a| {
                            a.tags.contains(&t.id)
                                || a.specifications.as_array().is_some_and(|specs| {
                                    specs.iter().any(|s| {
                                        s["implementation"] == "TagSpecification" && s["value"].as_i64() == Some(t.id)
                                    })
                                })
                        })
                        .map(|a| a.id)
                        .collect();
                    json!({
                        "label": t.label,
                        "delayProfileIds": with(delay.iter().map(|d| (d.id, &d.tags)).collect(), t.id),
                        "importListIds": with(lists.iter().map(|p| (p.id, &p.tags)).collect(), t.id),
                        "notificationIds": with(notifications.iter().map(|p| (p.id, &p.tags)).collect(), t.id),
                        "restrictionIds": with(release.iter().map(|r| (r.id, &r.tags)).collect(), t.id),
                        "indexerIds": with(indexers.iter().map(|p| (p.id, &p.tags)).collect(), t.id),
                        "downloadClientIds": with(clients.iter().map(|p| (p.id, &p.tags)).collect(), t.id),
                        "autoTagIds": auto_ids,
                        "artistIds": with(artists.iter().map(|a| (a.id, &a.tags)).collect(), t.id),
                        "id": t.id,
                    })
                })
                .collect())
        })
        .await
}

pub async fn tag_details(State(state): State<AppState>) -> ApiResult<Json<Vec<Value>>> {
    Ok(Json(tag_details_all(&state).await?))
}

pub async fn tag_detail(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    tag_details_all(&state)
        .await?
        .into_iter()
        .find(|t| t["id"] == id)
        .map(Json)
        .ok_or_else(|| not_found("Tag", id))
}

/// `GET /language`, as recorded from the original.
fn languages_all() -> Vec<Value> {
    serde_json::from_str(include_str!("../../../schemas/lidarr/language.json")).unwrap_or_default()
}

pub async fn languages() -> Json<Vec<Value>> {
    Json(languages_all())
}

pub async fn language(Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    languages_all()
        .into_iter()
        .find(|l| l["id"] == id)
        .map(Json)
        .ok_or_else(ApiError::unknown_language)
}

/// `GET /indexerflag`: Lidarr's seven.
pub async fn indexer_flags() -> Json<Vec<Value>> {
    let flags = [
        (1, "Freeleech"),
        (2, "Halfleech"),
        (4, "DoubleUpload"),
        (8, "Internal"),
        (16, "Scene"),
        (32, "Freeleech75"),
        (64, "Freeleech25"),
    ];
    Json(
        flags
            .iter()
            .map(|(id, name)| json!({"id": id, "name": name, "nameLower": name.to_lowercase()}))
            .collect(),
    )
}

/// `GET /mediacover/artist/{id}/{file}` and `/mediacover/album/{id}/{file}`.
async fn cover(state: &AppState, folder: std::path::PathBuf, filename: &str) -> Response {
    let lower = filename.to_ascii_lowercase();
    let is_image = [".jpg", ".png", ".gif"]
        .iter()
        .any(|ext| lower.ends_with(ext) && lower.len() > ext.len());
    if !is_image || filename.contains(['/', '\\']) || filename.contains("..") {
        return StatusCode::NOT_FOUND.into_response();
    }
    let usable = |path: &std::path::Path| std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0);
    let mut path = folder.join(filename);
    if !usable(&path) {
        let ext_at = filename.rfind('.').unwrap_or(filename.len());
        let (stem, ext) = filename.split_at(ext_at);
        let full = stem
            .rsplit_once('-')
            .filter(|(_, size)| !size.is_empty() && size.bytes().all(|b| b.is_ascii_digit()))
            .map(|(name, _)| folder.join(format!("{name}{ext}")));
        match full {
            Some(full) if usable(&full) => path = full,
            _ => return crate::ui::static_not_found(state.personality()),
        }
    }
    let content_type = if lower.ends_with(".png") {
        "image/png"
    } else if lower.ends_with(".gif") {
        "image/gif"
    } else {
        "image/jpeg"
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => (
            [
                (axum::http::header::CONTENT_TYPE, content_type),
                (axum::http::header::CACHE_CONTROL, "max-age=31536000, public"),
            ],
            bytes,
        )
            .into_response(),
        Err(_) => crate::ui::static_not_found(state.personality()),
    }
}

pub async fn artist_cover(
    State(state): State<AppState>,
    Path((id, filename)): Path<(i64, String)>,
) -> Response {
    let folder = state.runtime().media_cover_dir.join(id.to_string());
    cover(&state, folder, &filename).await
}

pub async fn album_cover(
    State(state): State<AppState>,
    Path((id, filename)): Path<(i64, String)>,
) -> Response {
    let folder = state
        .runtime()
        .media_cover_dir
        .join("Albums")
        .join(id.to_string());
    cover(&state, folder, &filename).await
}

/// `GET /delayprofile/schema`: `DelayProfileService.GetDefaultProfile()`,
/// a new profile with the two standard protocols allowed and no delay
/// (the "Add" form of Settings > Profiles > Delay Profiles).
pub async fn delay_profile_schema() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "items": [
            {"name": "Usenet", "protocol": "UsenetDownloadProtocol", "allowed": true, "delay": 0},
            {"name": "Torrent", "protocol": "TorrentDownloadProtocol", "allowed": true, "delay": 0},
        ],
        "bypassIfHighestQuality": false,
        "bypassIfAboveCustomFormatScore": false,
        "minimumCustomFormatScore": 0,
        "order": 0,
        "tags": [],
    }))
}
