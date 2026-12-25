//! Prowlarr's own search (`SearchController`): `GET /search` across the
//! indexers the UI picks, `POST /search` to send one release found to a
//! download client, `POST /search/bulk` for several.

use axum::extract::{Request, State};
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};
use unarr_core::downloadclients::{App, ClientContext, DownloadClientDefinition};
use unarr_core::model::ProviderKind;
use unarr_core::prowlarr::search::{Criteria, NewznabRequest};
use unarr_core::prowlarr::service::{DownloadError, GrabError, NabIndexer, SearchError};
use unarr_core::store;
use unarr_core::validation::ValidationFailure;

use super::newznab::{protection_key, proxy_link, Caller};
use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::state::AppState;

/// `GET /search`: `query`, `type`, `indexerIds`, `categories`, `limit`,
/// `offset`. The releases as `ReleaseResource`, their links proxied.
pub async fn search(State(state): State<AppState>, request: Request) -> ApiResult<Json<Vec<Value>>> {
    let caller = Caller::from_request(&state, &request);
    let params = Params::from_uri(request.uri());
    let ints = |name: &str| -> Vec<i64> {
        params
            .all(name)
            .iter()
            .filter_map(|v| v.trim().parse().ok())
            .collect()
    };
    let categories = ints("categories");
    let mut nz = NewznabRequest {
        q: params.get("query").map(str::to_string),
        t: Some(
            params
                .get("type")
                .map_or_else(|| "search".to_string(), str::to_string),
        ),
        source: "Prowlarr".into(),
        cat: Some(
            categories
                .iter()
                .map(i64::to_string)
                .collect::<Vec<_>>()
                .join(","),
        ),
        server: caller.server.clone(),
        host: caller.host().await,
        limit: params.get("limit").and_then(|v| v.trim().parse().ok()),
        offset: params.get("offset").and_then(|v| v.trim().parse().ok()),
        ..NewznabRequest::default()
    };
    nz.query_to_params();
    let criteria = Criteria::from_request(&nz, ints("indexerIds"), true);
    let now = state.now();
    let service = state.prowlarr().clone();
    let searched = service.search(&criteria, now).await;
    state.check_health_after(unarr_core::health::CheckSet::Statuses);
    let releases = match searched {
        Ok(r) => r,
        Err(SearchError::Unavailable(message)) => {
            return Err(ApiError::ClientMessage(StatusCode::BAD_REQUEST, message))
        }
        // `GetSearchReleases` logs any other exception and answers nothing.
        Err(SearchError::Failed(e)) => {
            tracing::error!("Search failed: {}", e.message());
            Vec::new()
        }
    };
    let key = protection_key(&state).await?;
    service.remember(&releases);
    Ok(Json(
        releases
            .iter()
            .map(|r| {
                let title = r.title.clone().unwrap_or_default();
                let download = proxy_link(
                    &state,
                    &key,
                    r.download_url.as_deref(),
                    &caller.server,
                    r.indexer_id,
                    &title,
                );
                let magnet = r.torrent.as_ref().and_then(|t| {
                    proxy_link(
                        &state,
                        &key,
                        t.magnet_url.as_deref(),
                        &caller.server,
                        r.indexer_id,
                        &title,
                    )
                });
                r.to_resource(now, download, magnet)
            })
            .collect(),
    ))
}

/// `ValidateResource` of a grab: an indexer id and a guid.
fn validate(release: &Value) -> Vec<ValidationFailure> {
    let mut failures = Vec::new();
    let id = release["indexerId"].as_i64().unwrap_or(0);
    if id <= 0 {
        failures.push(ValidationFailure::greater_than("IndexerId", json!(id), 0));
    }
    let guid = release["guid"].as_str().unwrap_or("");
    if guid.trim().is_empty() {
        failures.push(ValidationFailure::not_empty(
            "Guid",
            release.get("guid").cloned().unwrap_or(Value::Null),
        ));
    }
    failures
}

/// The resource a grab answers with: what was sent, its blanks filled as
/// the binder fills them.
fn echoed(release: &Value) -> Value {
    let title = release["title"].as_str().map(str::to_string);
    let protocol = release["protocol"].as_str().unwrap_or("unknown").to_string();
    let extension = match protocol.as_str() {
        "torrent" => ".torrent",
        "usenet" => ".nzb",
        _ => "",
    };
    let mut out = json!({
        "age": release["age"].as_i64().unwrap_or(0),
        "ageHours": release["ageHours"].as_f64().unwrap_or(0.0),
        "ageMinutes": release["ageMinutes"].as_f64().unwrap_or(0.0),
        "fileName": format!("{}{extension}", title.clone().unwrap_or_default()),
        "imdbId": release["imdbId"].as_i64().unwrap_or(0),
        "indexerId": release["indexerId"].as_i64().unwrap_or(0),
        "protocol": protocol,
        "publishDate": release["publishDate"].as_str().unwrap_or("0001-01-01T00:00:00Z"),
        "size": release["size"].as_i64().unwrap_or(0),
        "tmdbId": release["tmdbId"].as_i64().unwrap_or(0),
        "tvMazeId": release["tvMazeId"].as_i64().unwrap_or(0),
        "tvdbId": release["tvdbId"].as_i64().unwrap_or(0),
    });
    if let Value::Object(sent) = release {
        for (k, v) in sent {
            if !v.is_null() && out.get(k).is_none() {
                out[k] = v.clone();
            }
        }
    }
    out
}

struct Grabber {
    clients: Vec<DownloadClientDefinition>,
    context: ClientContext,
}

async fn grabber(state: &AppState) -> ApiResult<Grabber> {
    let providers = state
        .db()
        .call(|c| store::providers::list_providers(c, ProviderKind::DownloadClient))
        .await?;
    let app = App::of(state.personality());
    Ok(Grabber {
        clients: providers
            .iter()
            .filter_map(|p| DownloadClientDefinition::from_provider(app, p))
            .collect(),
        context: ClientContext::new(state.http().client.clone(), state.now()),
    })
}

async fn nab_indexer(state: &AppState, id: i64) -> ApiResult<NabIndexer> {
    let row = state
        .db()
        .call(move |c| store::providers::get_provider(c, ProviderKind::Indexer, id))
        .await?
        .ok_or_else(|| super::indexers::not_found(ProviderKind::Indexer, id))?;
    NabIndexer::from_provider(&row).ok_or_else(|| {
        ApiError::ClientMessage(StatusCode::CONFLICT, "Getting release from indexer failed".into())
    })
}

/// One grab: `Err` as the controller answers it.
async fn grab_one(
    state: &AppState,
    grabber: &Grabber,
    release: &Value,
    caller: &Caller,
    client_id: Option<i64>,
) -> ApiResult<()> {
    let indexer_id = release["indexerId"].as_i64().unwrap_or(0);
    let guid = release["guid"].as_str().unwrap_or("");
    let service = state.prowlarr().clone();
    let Some(found) = service.remembered(indexer_id, guid) else {
        return Err(ApiError::NotFoundMessage(
            "Couldn't find requested release in cache, try searching again".into(),
        ));
    };
    let indexer = nab_indexer(state, indexer_id).await?;
    let client = match client_id {
        Some(id) => grabber
            .clients
            .iter()
            .find(|c| c.id == id && c.enable)
            .ok_or_else(|| ApiError::ServerMessage("Sequence contains no matching element".into()))?,
        None => service
            .pick_client(&grabber.clients, found.protocol, &indexer)
            .map_err(grab_error)?,
    };
    service
        .grab(
            &found,
            &indexer,
            client,
            &grabber.context,
            &caller.source,
            &caller.host().await,
            state.now(),
        )
        .await
        .map(|_| ())
        .map_err(grab_error)
}

fn grab_error(e: GrabError) -> ApiError {
    match e {
        GrabError::Rejected(m) => ApiError::ClientMessage(
            StatusCode::CONFLICT,
            format!("Download client rejected release: {m}"),
        ),
        GrabError::Download(DownloadError::Invalid(message)) => ApiError::ServerException {
            message,
            exception: "System.NotSupportedException".into(),
        },
        GrabError::Download(DownloadError::Unprepared(message)) => ApiError::ServerException {
            message,
            exception: "NzbDrone.Core.Indexers.Definitions.Cardigann.Exceptions.CardigannException".into(),
        },
        GrabError::Download(_) => {
            ApiError::ClientMessage(StatusCode::CONFLICT, "Getting release from indexer failed".into())
        }
        GrabError::NoClient(m) => ApiError::ServerException {
            message: m,
            exception: "NzbDrone.Core.Download.Clients.DownloadClientUnavailableException".into(),
        },
        GrabError::Other(m) => ApiError::ServerException {
            message: m,
            exception: "NzbDrone.Core.Download.Clients.DownloadClientException".into(),
        },
    }
}

async fn body_of(request: Request) -> ApiResult<Value> {
    let bytes = axum::body::to_bytes(request.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    serde_json::from_slice(&bytes).map_err(|e| ApiError::BadRequest(e.to_string()))
}

/// `POST /search`: one release to a download client, the one it names or
/// the indexer's.
pub async fn grab(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let caller = Caller::from_request(&state, &request);
    let release = body_of(request).await?;
    let failures = validate(&release);
    if !failures.is_empty() {
        return Err(ApiError::ValidationPascal(failures));
    }
    let grabber = grabber(&state).await?;
    let client_id = release["downloadClientId"].as_i64().filter(|id| *id != 0);
    grab_one(&state, &grabber, &release, &caller, client_id).await?;
    Ok(Json(echoed(&release)))
}

/// `POST /search/bulk`: each release to its client; those that fail are
/// left out, and none grabbed is a 400.
pub async fn grab_bulk(State(state): State<AppState>, request: Request) -> ApiResult<Json<Vec<Value>>> {
    let caller = Caller::from_request(&state, &request);
    let releases = body_of(request).await?;
    let releases: Vec<Value> = releases.as_array().cloned().unwrap_or_default();
    let mut failures = Vec::new();
    for r in &releases {
        failures.extend(validate(r));
    }
    if !failures.is_empty() {
        return Err(ApiError::ValidationPascal(failures));
    }
    let grabber = grabber(&state).await?;
    let mut grabbed = Vec::new();
    // Grouped by indexer, in the order the groups first appear.
    let mut order: Vec<i64> = Vec::new();
    for r in &releases {
        let id = r["indexerId"].as_i64().unwrap_or(0);
        if !order.contains(&id) {
            order.push(id);
        }
    }
    for id in order {
        for r in releases
            .iter()
            .filter(|r| r["indexerId"].as_i64().unwrap_or(0) == id)
        {
            match grab_one(&state, &grabber, r, &caller, None).await {
                Ok(()) => grabbed.push(echoed(r)),
                Err(ApiError::NotFoundMessage(m)) => tracing::error!("{m}"),
                Err(e) => tracing::error!("Failed to grab a release: {e:?}"),
            }
        }
    }
    if grabbed.is_empty() {
        return Err(ApiError::ClientMessage(
            StatusCode::BAD_REQUEST,
            "Failed to grab any release".into(),
        ));
    }
    Ok(Json(grabbed))
}
