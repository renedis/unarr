//! Writing Prowlarr's providers other than the indexers: applications,
//! indexer proxies, download clients and notifications, on the original's
//! `ProviderControllerBase` (`POST`, `PUT`, `DELETE`, `test`, `testall`,
//! `action`, `bulk`) with each kind's resource mapper, settings validator,
//! test and events (milestone 5e).
//!
//! The kinds share the controller; what differs is asked of [`Kind`]: the
//! attributes a resource carries beside its fields, what enables it, its
//! settings' validator, its test, and what a change sets off (an
//! application saved is synced, one deleted takes its mappings along).

use axum::extract::{Path, Request, State};
use axum::http::{header, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::applications::{Application, SyncLevel};
use unarr_core::store;
use unarr_core::validation::{self, ValidationFailure};

use super::indexers::not_found;
use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::routes::limits;
use crate::routes::providers::provider_resource;
use crate::schemas::{self, SchemaKind};
use crate::state::AppState;

/// One of the kinds this controller writes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Application,
    IndexerProxy,
    DownloadClient,
    Notification,
}

impl Kind {
    fn provider_kind(self) -> ProviderKind {
        match self {
            Kind::Application => ProviderKind::Application,
            Kind::IndexerProxy => ProviderKind::IndexerProxy,
            Kind::DownloadClient => ProviderKind::DownloadClient,
            Kind::Notification => ProviderKind::Notification,
        }
    }

    /// The resource's name, as the hub and the `Location` say it.
    fn resource(self) -> &'static str {
        match self {
            Kind::Application => "applications",
            Kind::IndexerProxy => "indexerproxy",
            Kind::DownloadClient => "downloadclient",
            Kind::Notification => "notification",
        }
    }

    /// The resource mapper's `ToModel`: what the kind keeps beside the
    /// fields, with the C# defaults of what is not sent.
    fn attributes(self, body: &Value, existing: Option<&Provider>) -> Value {
        let flag = |k: &str| json!(body[k].as_bool().unwrap_or(false));
        match self {
            Kind::Application => {
                let level = SyncLevel::parse(&body["syncLevel"]);
                json!({ "syncLevel": level.as_str(), "enable": level.enabled() })
            }
            Kind::IndexerProxy => json!({}),
            Kind::DownloadClient => json!({
                "enable": body["enable"].as_bool().unwrap_or(false),
                "priority": body["priority"].as_i64().unwrap_or(0),
                "categories": if body["categories"].is_array() {
                    body["categories"].clone()
                } else {
                    existing.map(|e| e.attributes["categories"].clone()).filter(|c| c.is_array()).unwrap_or(json!([]))
                },
            }),
            Kind::Notification => {
                let mut m = Map::new();
                for k in [
                    "onGrab",
                    "includeManualGrabs",
                    "onHealthIssue",
                    "includeHealthWarnings",
                    "onHealthRestored",
                    "onApplicationUpdate",
                ] {
                    m.insert(k.into(), flag(k));
                }
                Value::Object(m)
            }
        }
    }

    /// `ProviderDefinition.Enable` as each definition overrides it.
    fn enabled(self, p: &Provider) -> bool {
        let a = &p.attributes;
        match self {
            Kind::Application => SyncLevel::parse(&a["syncLevel"]).enabled(),
            Kind::IndexerProxy => !p.tags.is_empty(),
            Kind::DownloadClient => a["enable"].as_bool().unwrap_or(false),
            Kind::Notification => [
                "onGrab",
                "onHealthIssue",
                "onHealthRestored",
                "onApplicationUpdate",
            ]
            .iter()
            .any(|k| a[*k].as_bool().unwrap_or(false)),
        }
    }

    /// `definition.Settings.Validate()`.
    fn validate_settings(self, state: &AppState, p: &Provider) -> Vec<ValidationFailure> {
        match self {
            Kind::Application => Application::from_provider(p)
                .map(|a| a.settings.validate())
                .unwrap_or_default(),
            Kind::IndexerProxy => unarr_core::prowlarr::proxies::validate(p),
            Kind::DownloadClient => {
                let app = state.downloads().clients().app();
                unarr_core::downloadclients::ClientKind::from_implementation(&p.implementation)
                    .map(|k| {
                        unarr_core::downloadclients::ClientSettings::from_value(app, k, &p.settings)
                            .validate()
                    })
                    .unwrap_or_default()
            }
            Kind::Notification => unarr_core::prowlarr::notifications::validate(p),
        }
    }

    /// `_providerFactory.Test(definition)`.
    async fn test(self, state: &AppState, p: &Provider) -> ApiResult<Vec<ValidationFailure>> {
        let now = state.now();
        match self {
            Kind::Application => {
                let Some(app) = Application::from_provider(p) else {
                    return Ok(vec![unsupported(p)]);
                };
                let failures = state.applications().test(&app).await;
                state
                    .applications()
                    .record_test(p.id, failures.is_empty(), now)
                    .await;
                Ok(failures)
            }
            Kind::IndexerProxy => Ok(state.prowlarr().test_proxy(p).await),
            Kind::DownloadClient => {
                let clients = state.downloads().clients();
                match unarr_core::downloadclients::DownloadClientDefinition::from_provider(clients.app(), p) {
                    Some(definition) => Ok(clients.test(&definition, now).await?),
                    None => Ok(vec![unsupported(p)]),
                }
            }
            Kind::Notification => {
                let runtime = state.commands()?;
                match unarr_core::prowlarr::notifications::test(runtime.notifier(), p, now).await {
                    unarr_core::notifications::TestOutcome::Failures(f) => Ok(f),
                    unarr_core::notifications::TestOutcome::Error(message) => {
                        Err(ApiError::Internal(anyhow::anyhow!(message)))
                    }
                }
            }
        }
    }
}

fn unsupported(p: &Provider) -> ValidationFailure {
    ValidationFailure::error(
        "",
        &format!(
            "Test was aborted due to an error: Unarr's Prowlarr does not drive {} yet",
            p.implementation
        ),
    )
}

async fn body_of(request: Request) -> ApiResult<(Params, Value)> {
    let params = Params::from_uri(request.uri());
    let bytes = axum::body::to_bytes(request.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok((params, body))
}

async fn find(state: &AppState, kind: Kind, id: i64) -> anyhow::Result<Option<Provider>> {
    let k = kind.provider_kind();
    state
        .db()
        .call(move |c| store::providers::get_provider(c, k, id))
        .await
}

async fn all(state: &AppState, kind: Kind) -> anyhow::Result<Vec<Provider>> {
    let k = kind.provider_kind();
    state
        .db()
        .call(move |c| store::providers::list_providers(c, k))
        .await
}

/// The shared rules of `ProviderControllerBase`.
async fn validate_resource(state: &AppState, kind: Kind, body: &Value, id: i64, post: bool) -> ApiResult<()> {
    let mut failures = Vec::new();
    let name = body["name"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("Name", body["name"].clone()));
    }
    if all(state, kind)
        .await?
        .iter()
        .any(|p| p.name.eq_ignore_ascii_case(name) && p.id != id)
    {
        failures.push(ValidationFailure::rule(
            "Name",
            "PredicateValidator",
            "Should be unique",
            body["name"].clone(),
        ));
    }
    for (key, property) in [
        ("implementation", "Implementation"),
        ("configContract", "ConfigContract"),
    ] {
        if body[key].as_str().unwrap_or("").trim().is_empty() {
            failures.push(ValidationFailure::not_empty(property, body[key].clone()));
        }
    }
    if kind == Kind::DownloadClient {
        failures.extend(limits::priority_failure(state.personality(), body));
    }
    if post && !body["fields"].is_array() {
        failures.push(ValidationFailure::not_null("Fields"));
    }
    if failures.is_empty() {
        Ok(())
    } else {
        Err(ApiError::ValidationPascal(failures))
    }
}

/// `ProviderResourceMapper.ToModel`.
fn to_model(
    state: &AppState,
    kind: Kind,
    body: &Value,
    id: i64,
    existing: Option<&Provider>,
) -> ApiResult<Provider> {
    let implementation = body["implementation"].as_str().unwrap_or("").to_string();
    let Some(schema) = schemas::lookup(
        state.personality(),
        SchemaKind::Provider(kind.provider_kind()),
        &implementation,
    ) else {
        return Err(ApiError::BadRequest(format!(
            "Unknown implementation {implementation:?}"
        )));
    };
    let settings = schemas::read_fields(
        state.personality(),
        schema,
        schemas::sent_fields(body)?,
        existing.map(|e| &e.settings),
    )?;
    Ok(Provider {
        kind: kind.provider_kind(),
        id,
        name: body["name"].as_str().unwrap_or("").to_string(),
        implementation,
        config_contract: body["configContract"].as_str().unwrap_or("").to_string(),
        settings,
        // The original's table of download clients has no column for them.
        tags: match kind {
            Kind::DownloadClient => Vec::new(),
            _ => limits::tags_of(&body["tags"]),
        },
        attributes: kind.attributes(body, existing),
    })
}

fn verify(failures: Vec<ValidationFailure>, include_warnings: bool) -> ApiResult<()> {
    match validation::blocking(failures, include_warnings) {
        Some(failures) => Err(ApiError::Validation(failures)),
        None => Ok(()),
    }
}

fn broadcast(state: &AppState, kind: Kind, action: &str, resource: Value) {
    state
        .hub()
        .broadcast(kind.resource(), json!({ "action": action, "resource": resource }));
    state.providers_changed();
}

/// What a change sets off: an application saved is synced
/// (`ProviderAddedEvent<IApplication>` and its update), one deleted takes
/// its mappings and status along.
fn after_save(state: &AppState, kind: Kind, id: i64) {
    if kind == Kind::Application {
        let now = state.now();
        state
            .applications()
            .spawn(move |a| async move { a.application_saved(id, now).await });
    }
    if kind == Kind::IndexerProxy {
        state.prowlarr().proxies_changed();
    }
}

async fn after_delete(state: &AppState, kind: Kind, ids: &[i64]) -> anyhow::Result<()> {
    let k = kind.provider_kind();
    let ids = ids.to_vec();
    state
        .db()
        .call(move |c| {
            for id in &ids {
                store::provider_status::delete_provider_status(c, k, *id)?;
                if k == ProviderKind::Application {
                    store::prowlarr::delete_indexer_mappings_of_app(c, *id)?;
                }
            }
            Ok(())
        })
        .await?;
    if kind == Kind::IndexerProxy {
        state.prowlarr().proxies_changed();
    }
    Ok(())
}

/// `POST /{kind}`: validated, tested when enabled (unless `forceSave`),
/// stored; 201 with the resource.
pub async fn create(state: AppState, kind: Kind, request: Request) -> ApiResult<Response> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceSave", false);
    validate_resource(&state, kind, &body, 0, true).await?;
    let mut model = to_model(&state, kind, &body, 0, None)?;
    if kind.enabled(&model) {
        verify(kind.validate_settings(&state, &model), !force)?;
        verify(kind.test(&state, &model).await?, !force)?;
    }
    let pk = kind.provider_kind();
    let stored = state
        .db()
        .call(move |c| {
            model.id = store::providers::next_provider_id(c, pk)?;
            store::providers::insert_provider(c, &model)?;
            Ok(model)
        })
        .await?;
    let resource = provider_resource(state.personality(), &stored);
    broadcast(&state, kind, "created", resource.clone());
    after_save(&state, kind, stored.id);
    let location = format!(
        "{}/api/v1/{}/{}",
        state.settings().url_base,
        kind.resource(),
        stored.id
    );
    Ok((
        StatusCode::CREATED,
        [(header::LOCATION, location)],
        Json(resource),
    )
        .into_response())
}

/// An application saved with another server's address: its mappings name
/// the old server's indexer ids, which on the new one may be the user's own
/// indexers, that the next sync would overwrite or delete. They are
/// forgotten, and the sync adopts what the new server holds of Prowlarr's
/// (a deliberate difference, DESIGN.md section 27: the original keeps
/// them).
fn application_moved(before: &Provider, after: &Provider) -> bool {
    let url = |p: &Provider| {
        p.settings["baseUrl"]
            .as_str()
            .unwrap_or("")
            .trim()
            .trim_end_matches('/')
            .to_ascii_lowercase()
    };
    url(before) != url(after)
}

/// `PUT /{kind}/{id}`: 202 with the resource.
pub async fn update(state: AppState, kind: Kind, route_id: i64, request: Request) -> ApiResult<Response> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceSave", false);
    let id = body["id"].as_i64().filter(|i| *i > 0).unwrap_or(route_id);
    validate_resource(&state, kind, &body, id, false).await?;
    let existing = find(&state, kind, id)
        .await?
        .ok_or_else(|| not_found(kind.provider_kind(), id))?;
    let model = to_model(&state, kind, &body, id, Some(&existing))?;
    if kind.enabled(&model) {
        verify(kind.validate_settings(&state, &model), !force)?;
        if !force {
            verify(kind.test(&state, &model).await?, true)?;
        }
    }
    let saved = model.clone();
    let moved = kind == Kind::Application && application_moved(&existing, &model);
    state
        .db()
        .call(move |c| {
            store::providers::update_provider(c, &saved)?;
            if moved {
                store::prowlarr::delete_indexer_mappings_of_app(c, saved.id)?;
            }
            Ok(())
        })
        .await?;
    let resource = provider_resource(state.personality(), &model);
    broadcast(&state, kind, "updated", resource.clone());
    after_save(&state, kind, id);
    Ok((StatusCode::ACCEPTED, Json(resource)).into_response())
}

/// `DELETE /{kind}/{id}`: `{}`.
pub async fn delete(state: AppState, kind: Kind, id: i64) -> ApiResult<Json<Value>> {
    delete_ids(&state, kind, vec![id], true).await?;
    Ok(Json(json!({})))
}

async fn delete_ids(state: &AppState, kind: Kind, ids: Vec<i64>, event: bool) -> ApiResult<()> {
    let k = kind.provider_kind();
    let deleted = ids.clone();
    state
        .db()
        .call(move |c| {
            for id in &deleted {
                store::providers::delete_provider(c, k, *id)?;
            }
            Ok(())
        })
        .await?;
    after_delete(state, kind, &ids).await?;
    // `ProviderDeletedEvent` is relayed; the bulk event is not.
    if event {
        for id in ids {
            broadcast(state, kind, "deleted", json!({ "id": id }));
        }
    } else {
        state.providers_changed();
    }
    Ok(())
}

/// `DELETE /{kind}/bulk`.
pub async fn bulk_delete(state: AppState, kind: Kind, request: Request) -> ApiResult<Json<Value>> {
    let (_, body) = body_of(request).await?;
    let ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    delete_ids(&state, kind, ids, false).await?;
    Ok(Json(json!({})))
}

/// `PUT /{kind}/bulk`: tags added, removed or replaced, and what the
/// kind's bulk resource carries; 202 with the resources.
pub async fn bulk_update(state: AppState, kind: Kind, request: Request) -> ApiResult<Response> {
    let (_, body) = body_of(request).await?;
    let mut ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Err(ApiError::ServerException {
            message: "ids must be provided".into(),
            exception: "NzbDrone.Core.Exceptions.BadRequestException".into(),
        });
    }
    let mut updated = Vec::new();
    for id in &ids {
        let Some(mut p) = find(&state, kind, *id).await? else {
            return Err(not_found(kind.provider_kind(), *id));
        };
        if let Some(tags) = body["tags"].as_array() {
            let tags: Vec<i64> = tags.iter().filter_map(Value::as_i64).collect();
            match body["applyTags"]
                .as_str()
                .unwrap_or("add")
                .to_ascii_lowercase()
                .as_str()
            {
                "remove" => p.tags.retain(|t| !tags.contains(t)),
                "replace" => p.tags = limits::tags_of(&json!(tags)),
                _ => {
                    for t in tags {
                        if !p.tags.contains(&t) {
                            p.tags.push(t);
                        }
                    }
                }
            }
        }
        match kind {
            Kind::Application => {
                if !body["syncLevel"].is_null() && body.get("syncLevel").is_some() {
                    let level = SyncLevel::parse(&body["syncLevel"]);
                    p.attributes["syncLevel"] = json!(level.as_str());
                    p.attributes["enable"] = json!(level.enabled());
                }
            }
            Kind::DownloadClient => {
                if let Some(v) = body["enable"].as_bool() {
                    p.attributes["enable"] = json!(v);
                }
                if let Some(v) = body["priority"].as_i64() {
                    p.attributes["priority"] = json!(v);
                }
            }
            Kind::IndexerProxy | Kind::Notification => {}
        }
        updated.push(p);
    }
    let mut saved = updated.clone();
    if kind == Kind::DownloadClient {
        saved.iter_mut().for_each(|p| p.tags.clear());
    }
    state
        .db()
        .call(move |c| {
            for p in &saved {
                store::providers::update_provider(c, p)?;
            }
            Ok(())
        })
        .await?;
    // `ProviderBulkUpdatedEvent`, which the controller does not relay.
    let out: Vec<Value> = updated
        .iter()
        .map(|p| provider_resource(state.personality(), p))
        .collect();
    state.providers_changed();
    if kind == Kind::IndexerProxy {
        state.prowlarr().proxies_changed();
    }
    Ok((StatusCode::ACCEPTED, Json(out)).into_response())
}

/// `POST /{kind}/test`: `{}`, or 400 with the failures.
pub async fn test(state: AppState, kind: Kind, request: Request) -> ApiResult<Json<Value>> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceTest", false);
    let id = body["id"].as_i64().unwrap_or(0);
    let existing = if id > 0 {
        find(&state, kind, id).await?
    } else {
        None
    };
    let model = to_model(&state, kind, &body, id, existing.as_ref())?;
    verify(kind.validate_settings(&state, &model), !force)?;
    verify(kind.test(&state, &model).await?, true)?;
    Ok(Json(json!({})))
}

/// `POST /{kind}/testall`: each enabled one whose settings are valid,
/// tested; 400 when one fails.
pub async fn test_all(state: AppState, kind: Kind) -> ApiResult<Response> {
    let mut results = Vec::new();
    let mut ok = true;
    for p in all(&state, kind).await? {
        if !kind.enabled(&p) || validation::has_errors(&kind.validate_settings(&state, &p)) {
            continue;
        }
        let failures = kind.test(&state, &p).await?;
        let valid = !validation::has_errors(&failures);
        ok &= valid;
        results.push(json!({
            "id": p.id,
            "isValid": valid,
            "validationFailures": failures.iter().map(ValidationFailure::to_plain_json).collect::<Vec<_>>(),
        }));
    }
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    Ok((status, Json(results)).into_response())
}

/// `POST /{kind}/action/{name}`: no action of these kinds answers
/// anything but nothing.
pub async fn action(_state: AppState, _kind: Kind, request: Request) -> ApiResult<Json<Value>> {
    let _ = body_of(request).await?;
    Ok(Json(json!({})))
}

/// A route the original's controller marks `[NonAction]`: 404, no body.
pub async fn no_action() -> StatusCode {
    StatusCode::NOT_FOUND
}

macro_rules! kind_routes {
    ($module:ident, $kind:expr) => {
        pub mod $module {
            use super::*;

            pub async fn create(State(state): State<AppState>, request: Request) -> ApiResult<Response> {
                super::create(state, $kind, request).await
            }
            pub async fn update(
                State(state): State<AppState>,
                Path(id): Path<i64>,
                request: Request,
            ) -> ApiResult<Response> {
                super::update(state, $kind, id, request).await
            }
            pub async fn delete(
                State(state): State<AppState>,
                Path(id): Path<i64>,
            ) -> ApiResult<Json<Value>> {
                super::delete(state, $kind, id).await
            }
            pub async fn bulk_update(State(state): State<AppState>, request: Request) -> ApiResult<Response> {
                super::bulk_update(state, $kind, request).await
            }
            pub async fn bulk_delete(
                State(state): State<AppState>,
                request: Request,
            ) -> ApiResult<Json<Value>> {
                super::bulk_delete(state, $kind, request).await
            }
            pub async fn test(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
                super::test(state, $kind, request).await
            }
            pub async fn test_all(State(state): State<AppState>) -> ApiResult<Response> {
                super::test_all(state, $kind).await
            }
            pub async fn action(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
                super::action(state, $kind, request).await
            }
            /// `PUT` and `DELETE /bulk`; the notifications' and indexer
            /// proxies' controllers mark them `[NonAction]`: nothing
            /// answers there.
            pub fn bulk_routes() -> axum::routing::MethodRouter<AppState> {
                if matches!($kind, Kind::Notification | Kind::IndexerProxy) {
                    axum::routing::put(super::no_action).delete(super::no_action)
                } else {
                    axum::routing::put(bulk_update).delete(bulk_delete)
                }
            }
        }
    };
}

kind_routes!(applications, Kind::Application);
kind_routes!(proxies, Kind::IndexerProxy);
kind_routes!(download_clients, Kind::DownloadClient);
kind_routes!(notifications, Kind::Notification);
