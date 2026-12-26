//! Writing Prowlarr's indexers (`IndexerController`, on
//! `ProviderControllerBase`): add, update, delete, test, test all and bulk,
//! for Newznab and Torznab; the test for every implementation Unarr runs
//! (the other writes are milestone 5e's).

use axum::extract::{Path, Request, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::prowlarr::service::NabIndexer;
use unarr_core::store;
use unarr_core::validation::{self, ValidationFailure};

use super::indexers::not_found;
use crate::error::{ApiError, ApiResult};
use crate::query::Params;
use crate::state::AppState;

const KIND: ProviderKind = ProviderKind::Indexer;
const PRIVATE_VALUE: &str = "********";

async fn body_of(request: Request) -> ApiResult<(Params, Value)> {
    let params = Params::from_uri(request.uri());
    let bytes = axum::body::to_bytes(request.into_body(), 16 * 1024 * 1024)
        .await
        .map_err(|e| ApiError::BadRequest(e.to_string()))?;
    let body = serde_json::from_slice(&bytes).map_err(|e| ApiError::BadRequest(e.to_string()))?;
    Ok((params, body))
}

async fn find(state: &AppState, id: i64) -> anyhow::Result<Option<Provider>> {
    state
        .db()
        .call(move |c| store::providers::get_provider(c, KIND, id))
        .await
}

/// The shared rules of `ProviderControllerBase` and `IndexerController`.
async fn validate_resource(state: &AppState, body: &Value, id: i64, post: bool) -> ApiResult<()> {
    let mut failures = Vec::new();
    let name = body["name"].as_str().unwrap_or("");
    if name.trim().is_empty() {
        failures.push(ValidationFailure::not_empty("Name", body["name"].clone()));
    }
    let all = state
        .db()
        .call(|c| store::providers::list_providers(c, KIND))
        .await?;
    if all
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
    let profile = body["appProfileId"].as_i64().unwrap_or(0);
    if profile <= 0 {
        failures.push(ValidationFailure::greater_than("AppProfileId", json!(profile), 0));
    } else {
        let exists = state
            .db()
            .call(move |c| store::prowlarr::get_app_sync_profile(c, profile))
            .await?
            .is_some();
        if !exists {
            failures.push(ValidationFailure::rule(
                "AppProfileId",
                "AppProfileExistsValidator",
                "App Profile does not exist",
                json!(profile),
            ));
        }
    }
    let priority = body["priority"].as_i64().unwrap_or(0);
    if !(1..=50).contains(&priority) {
        let mut f = ValidationFailure::rule(
            "Priority",
            "InclusiveBetweenValidator",
            &format!("'Priority' must be between 1 and 50. You entered {priority}."),
            json!(priority),
        );
        f.placeholders = vec![
            ("from".into(), json!(1)),
            ("to".into(), json!(50)),
            ("value".into(), json!(priority)),
        ];
        failures.push(f);
    }
    let client = body["downloadClientId"].as_i64().unwrap_or(0);
    if client > 0 {
        let exists = state
            .db()
            .call(move |c| store::providers::get_provider(c, ProviderKind::DownloadClient, client))
            .await?
            .is_some();
        if !exists {
            failures.push(ValidationFailure::rule(
                "DownloadClientId",
                "DownloadClientExistsValidator",
                "Download Client does not exist",
                json!(client),
            ));
        }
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

/// Set `value` at the dotted `name` of `settings`.
fn set_path(settings: &mut Map<String, Value>, name: &str, value: Value) {
    match name.split_once('.') {
        Some((head, rest)) => {
            let child = settings.entry(head.to_string()).or_insert_with(|| json!({}));
            if !child.is_object() {
                *child = json!({});
            }
            if let Value::Object(map) = child {
                set_path(map, rest, value);
            }
        }
        None => {
            settings.insert(name.to_string(), value);
        }
    }
}

fn get_path<'a>(settings: &'a Value, name: &str) -> &'a Value {
    name.split('.').fold(settings, |v, key| &v[key])
}

/// `IndexerResourceMapper.ToModel`: the stored indexer a resource
/// describes; a private field sent back masked keeps the stored value. No
/// fields at all is refused (`SchemaBuilder.ReadFromSchema`).
fn to_model(
    body: &Value,
    id: i64,
    existing: Option<&Provider>,
    now: chrono::DateTime<chrono::Utc>,
) -> ApiResult<Provider> {
    let Some(fields) = body["fields"].as_array() else {
        return Err(ApiError::ServerException {
            message: "Object reference not set to an instance of an object.".into(),
            exception: "System.NullReferenceException".into(),
        });
    };
    // The settings are the fields alone: what is not a field (the site's
    // capabilities) is gone until the indexer is enabled and saved again.
    let mut settings = json!({});
    if let Value::Object(map) = &mut settings {
        for field in fields {
            let Some(name) = field["name"].as_str() else {
                continue;
            };
            let mut value = field.get("value").cloned().unwrap_or(Value::Null);
            if value.as_str() == Some(PRIVATE_VALUE) {
                value = existing
                    .map(|e| get_path(&e.settings, name).clone())
                    .unwrap_or(Value::Null);
            }
            set_path(map, name, value);
        }
    }
    let int = |key: &str, default: i64| body[key].as_i64().unwrap_or(default);
    let added = existing
        .and_then(|e| e.attributes["added"].as_str().map(str::to_string))
        .unwrap_or_else(|| unarr_core::time::format_utc(now));
    Ok(Provider {
        kind: KIND,
        id,
        name: body["name"].as_str().unwrap_or("").to_string(),
        implementation: body["implementation"].as_str().unwrap_or("").to_string(),
        config_contract: body["configContract"].as_str().unwrap_or("").to_string(),
        settings,
        tags: body["tags"]
            .as_array()
            .map(|a| a.iter().filter_map(Value::as_i64).collect())
            .unwrap_or_default(),
        attributes: json!({
            "enable": body["enable"].as_bool().unwrap_or(false),
            "priority": int("priority", 25),
            "added": added,
            "redirect": body["redirect"].as_bool().unwrap_or(false),
            "appProfileId": int("appProfileId", 1),
            "downloadClientId": int("downloadClientId", 0),
        }),
    })
}

/// `GetCachedDefinition` of a file that is not named or that no definition
/// has.
fn no_definition() -> ApiError {
    ApiError::ServerException {
        message: "Value cannot be null. (Parameter 'fileKey')".into(),
        exception: "System.ArgumentNullException".into(),
    }
}

/// `IndexerFactory.Create`/`Update` map a Cardigann indexer's definition
/// before they store it: one that could not be read back is refused.
async fn check_definition(state: &AppState, p: &Provider) -> ApiResult<()> {
    if p.implementation != "Cardigann" {
        return Ok(());
    }
    let (definitions, p) = (state.prowlarr_definitions(), p.clone());
    tokio::task::spawn_blocking(move || definitions.resource_by_id(&p))
        .await
        .map_err(anyhow::Error::from)?
        .map(|_| ())
        .ok_or_else(no_definition)
}

/// `IndexerResourceMapper.ToModel` for a Cardigann indexer: the fields the
/// definition declares go to `extraFieldData`, each as its type reads it
/// (`MapValue`); one the definition does not know is refused.
async fn with_definition_fields(state: &AppState, body: &Value, mut p: Provider) -> ApiResult<Provider> {
    if p.implementation != "Cardigann" {
        return Ok(p);
    }
    let file = p.settings["definitionFile"].as_str().unwrap_or("").to_string();
    if file.trim().is_empty() {
        return Ok(p);
    }
    let definitions = state.prowlarr_definitions().definitions();
    let definition = tokio::task::spawn_blocking(move || definitions.load(&file))
        .await
        .map_err(anyhow::Error::from)?
        .map_err(|_| no_definition())?;
    let settings = definition.settings.unwrap_or_default();
    let standard = |name: &str| {
        name == "definitionFile"
            || name == "baseUrl"
            || name.starts_with("baseSettings.")
            || name.starts_with("torrentBaseSettings.")
    };
    let mut extra = p.settings["extraFieldData"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    for field in body["fields"].as_array().into_iter().flatten() {
        let Some(name) = field["name"].as_str() else {
            continue;
        };
        if standard(name) {
            continue;
        }
        let value = field.get("value").cloned().unwrap_or(Value::Null);
        let text = match &value {
            Value::String(s) => s.clone(),
            Value::Null => String::new(),
            Value::Bool(b) => if *b { "True" } else { "False" }.to_string(),
            other => other.to_string(),
        };
        if name == "cardigannCaptcha" {
            extra.insert("CAPTCHA".into(), json!(text));
            continue;
        }
        let Some(setting) = settings.iter().find(|s| s.name.as_deref() == Some(name)) else {
            return Err(ApiError::ServerException {
                message: format!("Unknown Cardigann setting. (Parameter '{name}')"),
                exception: "System.ArgumentOutOfRangeException".into(),
            });
        };
        let mapped = match setting.kind.as_deref() {
            Some("select") => json!(text.trim().parse::<i64>().unwrap_or(0)),
            Some("checkbox") => json!(text.trim().eq_ignore_ascii_case("true")),
            _ => json!(text),
        };
        extra.insert(name.to_string(), mapped);
    }
    if let Some(o) = p.settings.as_object_mut() {
        for name in extra.keys() {
            o.remove(name);
        }
        o.remove("cardigannCaptcha");
        o.insert("extraFieldData".into(), Value::Object(extra));
    }
    Ok(p)
}

fn nab_of(p: &Provider) -> ApiResult<NabIndexer> {
    NabIndexer::from_provider(p).ok_or_else(|| {
        ApiError::Validation(vec![ValidationFailure::error(
            "",
            &format!(
                "Test was aborted due to an error: {} indexers are not run by Unarr's Prowlarr",
                p.implementation
            ),
        )])
    })
}

/// `IndexerController.Validate`: Usenet indexers redirect; then the
/// settings' own rules.
fn validate_definition(p: &Provider, include_warnings: bool) -> ApiResult<()> {
    let Some(indexer) = NabIndexer::from_provider(p) else {
        return Ok(());
    };
    if indexer.protocol == unarr_core::prowlarr::release::Protocol::Usenet && !indexer.redirect {
        return Err(ApiError::ValidationPlain(vec![ValidationFailure::bare(
            "Redirect",
            "Redirect must be enabled for Usenet indexers",
        )]));
    }
    // The settings' own rules (`*SettingsValidator`).
    let failures = unarr_core::prowlarr::validators::validate(p);
    verify(failures, include_warnings)
}

fn verify(failures: Vec<ValidationFailure>, include_warnings: bool) -> ApiResult<()> {
    match validation::blocking(failures, include_warnings) {
        Some(failures) => Err(ApiError::ValidationPascal(failures)),
        None => Ok(()),
    }
}

/// `_providerFactory.Test`.
async fn test_provider(state: &AppState, p: &Provider) -> ApiResult<Vec<ValidationFailure>> {
    let indexer = nab_of(p)?;
    Ok(state
        .prowlarr()
        .test(&indexer, state.now())
        .await
        .into_iter()
        .map(|m| ValidationFailure::error("", &m))
        .collect())
}

/// `IndexerFactory.Create`/`Update` for Newznab and Torznab: the site's
/// capabilities fetched and kept in the settings. A fetch that fails fails
/// the save of a Newznab or Torznab, as the exception it throws there does:
/// the indexer is not stored without them (an `<error>` answer gives the
/// defaults, as there).
async fn with_capabilities(state: &AppState, mut p: Provider) -> ApiResult<Provider> {
    let enable = p.attributes["enable"].as_bool().unwrap_or(false);
    if let (true, Some(indexer)) = (enable, NabIndexer::from_provider(&p)) {
        let nab = indexer.engine == unarr_core::prowlarr::service::IndexerEngine::Nab;
        match state.prowlarr().capabilities(&indexer).await {
            Ok(caps) => p.settings["capabilities"] = caps.to_stored(),
            Err(e) if nab => {
                let (message, exception) = unarr_core::prowlarr::service::capabilities_exception(&e);
                return Err(ApiError::ServerException {
                    message,
                    exception: exception.into(),
                });
            }
            Err(_) => {}
        }
    }
    Ok(p)
}

async fn resource(state: &AppState, id: i64) -> ApiResult<Value> {
    let p = find(state, id).await?.ok_or_else(|| not_found(KIND, id))?;
    let definitions = state.prowlarr_definitions();
    tokio::task::spawn_blocking(move || definitions.resource_by_id(&p))
        .await
        .map_err(anyhow::Error::from)?
        .ok_or_else(|| not_found(KIND, id))
}

fn broadcast(state: &AppState, action: &str, resource: Value) {
    state
        .hub()
        .broadcast("indexer", json!({ "action": action, "resource": resource }));
}

/// `POST /indexer`: validated, tested when enabled (unless `forceSave`),
/// stored; 201 with the resource.
pub async fn create(State(state): State<AppState>, request: Request) -> ApiResult<Response> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceSave", false);
    validate_resource(&state, &body, 0, true).await?;
    let model = to_model(&body, 0, None, state.now())?;
    let model = with_definition_fields(&state, &body, model).await?;
    let enable = model.attributes["enable"].as_bool().unwrap_or(false);
    if enable {
        validate_definition(&model, !force)?;
        let failures = test_provider(&state, &model).await?;
        verify(failures, !force)?;
    }
    let mut model = with_capabilities(&state, model).await?;
    check_definition(&state, &model).await?;
    let id = state
        .db()
        .call(move |c| {
            model.id = store::providers::next_provider_id(c, KIND)?;
            store::providers::insert_provider(c, &model)?;
            Ok(model.id)
        })
        .await?;
    state.prowlarr().clear_capabilities();
    let resource = resource(&state, id).await?;
    broadcast(&state, "created", resource.clone());
    // `ProviderAddedEvent<IIndexer>`: the applications get it.
    let now = state.now();
    state
        .applications()
        .spawn(move |a| async move { a.indexer_added(id, now).await });
    Ok((StatusCode::CREATED, Json(resource)).into_response())
}

/// `PUT /indexer/{id}`: 202 with the resource.
pub async fn update(
    State(state): State<AppState>,
    Path(id): Path<i64>,
    request: Request,
) -> ApiResult<Response> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceSave", false);
    let id = body["id"].as_i64().filter(|i| *i > 0).unwrap_or(id);
    validate_resource(&state, &body, id, false).await?;
    let existing = find(&state, id).await?.ok_or_else(|| not_found(KIND, id))?;
    let model = to_model(&body, id, Some(&existing), state.now())?;
    let model = with_definition_fields(&state, &body, model).await?;
    let enable = model.attributes["enable"].as_bool().unwrap_or(false);
    if enable {
        validate_definition(&model, !force)?;
        if !force {
            let failures = test_provider(&state, &model).await?;
            verify(failures, true)?;
        }
    }
    let model = with_capabilities(&state, model).await?;
    check_definition(&state, &model).await?;
    state
        .db()
        .call(move |c| store::providers::update_provider(c, &model))
        .await?;
    state.prowlarr().clear_capabilities();
    let resource = resource(&state, id).await?;
    broadcast(&state, "updated", resource.clone());
    // `ProviderUpdatedEvent<IIndexer>`: the applications at full sync.
    let now = state.now();
    state
        .applications()
        .spawn(move |a| async move { a.indexer_updated(id, now).await });
    Ok((StatusCode::ACCEPTED, Json(resource)).into_response())
}

/// `Delete(id)` raises `ProviderDeletedEvent`, which removes the indexer
/// from the applications; `Delete(ids)` raises the bulk event, which the
/// sync does not handle (the next scheduled sync removes them).
async fn delete_ids(state: &AppState, ids: Vec<i64>, event: bool) -> ApiResult<()> {
    let deleted = ids.clone();
    state
        .db()
        .call(move |c| {
            for id in &deleted {
                store::providers::delete_provider(c, KIND, *id)?;
                store::provider_status::delete_provider_status(c, KIND, *id)?;
            }
            store::prowlarr::delete_history_of_indexers(c, &deleted)?;
            Ok(())
        })
        .await?;
    for id in ids {
        // `ProviderDeletedEvent` is what the controller relays; the bulk
        // event it does not.
        if event {
            broadcast(state, "deleted", json!({ "id": id }));
        }
        if event {
            let now = state.now();
            state
                .applications()
                .spawn(move |a| async move { a.indexer_deleted(id, now).await });
        }
    }
    Ok(())
}

/// `DELETE /indexer/{id}`: `{}`, whether it was there or not.
pub async fn delete(State(state): State<AppState>, Path(id): Path<i64>) -> ApiResult<Json<Value>> {
    delete_ids(&state, vec![id], true).await?;
    Ok(Json(json!({})))
}

/// `DELETE /indexer/bulk`.
pub async fn bulk_delete(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let (_, body) = body_of(request).await?;
    let ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    delete_ids(&state, ids, false).await?;
    Ok(Json(json!({})))
}

/// `PUT /indexer/bulk`: tags added, removed or replaced, and the flags
/// `IndexerBulkResource` carries; 202 with the resources.
pub async fn bulk_update(State(state): State<AppState>, request: Request) -> ApiResult<Response> {
    let (_, body) = body_of(request).await?;
    let mut ids: Vec<i64> = body["ids"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_i64).collect())
        .unwrap_or_default();
    // `Get(ids)`: as the table holds them.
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
        let Some(mut p) = find(&state, *id).await? else {
            return Err(not_found(KIND, *id));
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
                "replace" => p.tags = tags,
                _ => {
                    for t in tags {
                        if !p.tags.contains(&t) {
                            p.tags.push(t);
                        }
                    }
                }
            }
        }
        if let Some(v) = body["enable"].as_bool() {
            p.attributes["enable"] = json!(v);
        }
        for key in ["appProfileId", "priority"] {
            if let Some(v) = body[key].as_i64() {
                p.attributes[key] = json!(v);
            }
        }
        if p.implementation == "Torznab" {
            for (key, setting) in [
                ("minimumSeeders", "appMinimumSeeders"),
                ("seedRatio", "seedRatio"),
                ("seedTime", "seedTime"),
                ("packSeedTime", "packSeedTime"),
                ("preferMagnetUrl", "preferMagnetUrl"),
            ] {
                if !body[key].is_null() && body.get(key).is_some() {
                    p.settings["torrentBaseSettings"][setting] = body[key].clone();
                }
            }
        }
        check_definition(&state, &p).await?;
        updated.push(p);
    }
    let saved = updated.clone();
    state
        .db()
        .call(move |c| {
            for p in &saved {
                store::providers::update_provider(c, p)?;
            }
            Ok(())
        })
        .await?;
    // `ProviderBulkUpdatedEvent<IIndexer>`.
    let now = state.now();
    let bulk = ids.clone();
    state
        .applications()
        .spawn(move |a| async move { a.indexers_bulk_updated(&bulk, now).await });
    let mut out = Vec::new();
    for p in updated {
        let mut r = resource(&state, p.id).await?;
        // The original maps these from a provider with no definition
        // attached, whose `IndexerUrls` (`GetBaseUrlFromSettings`) is one
        // empty link for Newznab and Torznab.
        if NabIndexer::from_provider(&p).is_some() {
            r["indexerUrls"] = json!([""]);
        }
        out.push(r);
    }
    Ok((StatusCode::ACCEPTED, Json(out)).into_response())
}

/// `POST /indexer/test`: `{}`, or 400 with the failures.
pub async fn test(State(state): State<AppState>, request: Request) -> ApiResult<Json<Value>> {
    let (params, body) = body_of(request).await?;
    let force = params.bool("forceTest", false);
    let id = body["id"].as_i64().unwrap_or(0);
    let existing = if id > 0 { find(&state, id).await? } else { None };
    let model = to_model(&body, id, existing.as_ref(), state.now())?;
    let model = with_definition_fields(&state, &body, model).await?;
    validate_definition(&model, !force)?;
    let failures = test_provider(&state, &model).await?;
    verify(failures, true)?;
    Ok(Json(json!({})))
}

/// `POST /indexer/action/{name}` (`ProviderControllerBase.RequestAction`):
/// a definition's links (`getUrls`), the captcha of a form login
/// (`checkCaptcha`); nothing for the other actions.
pub async fn action(
    State(state): State<AppState>,
    axum::extract::Path(name): axum::extract::Path<String>,
    request: Request,
) -> ApiResult<Json<Value>> {
    let (_, body) = body_of(request).await?;
    let id = body["id"].as_i64().unwrap_or(0);
    let existing = if id > 0 { find(&state, id).await? } else { None };
    let model = to_model(&body, id, existing.as_ref(), state.now())?;
    if model.implementation != "Cardigann" {
        return Ok(Json(json!({})));
    }
    // The router lowers the path; the original's names are `getUrls` and
    // `checkCaptcha`.
    match name.to_ascii_lowercase().as_str() {
        "geturls" => {
            let options: Vec<Value> = body["indexerUrls"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(|u| json!({"value": u, "name": u}))
                .collect();
            Ok(Json(json!({ "options": options })))
        }
        "checkcaptcha" => {
            let Some(indexer) = NabIndexer::from_provider(&model) else {
                return Ok(Json(json!({})));
            };
            match state.prowlarr().cardigann_captcha(&indexer).await {
                Ok(Some(c)) => {
                    use base64::Engine as _;
                    Ok(Json(json!({ "captchaRequest": {
                        "type": "image",
                        "contentType": c.content_type,
                        "imageData": base64::engine::general_purpose::STANDARD.encode(&c.image),
                    }})))
                }
                Ok(None) => Ok(Json(json!({}))),
                Err(e) => Err(ApiError::Internal(anyhow::anyhow!(e))),
            }
        }
        _ => Ok(Json(json!({}))),
    }
}

/// `POST /indexer/testall`: each enabled indexer whose settings are valid,
/// tested; 400 when one fails.
pub async fn test_all(State(state): State<AppState>) -> ApiResult<Response> {
    let all = state.prowlarr().indexers().await?;
    let mut results = Vec::new();
    let mut ok = true;
    for p in all
        .iter()
        .filter(|p| p.attributes["enable"].as_bool().unwrap_or(false))
    {
        let failures = match NabIndexer::from_provider(p) {
            Some(indexer) => state.prowlarr().test(&indexer, state.now()).await,
            None => continue,
        };
        ok &= failures.is_empty();
        results.push(json!({
            "id": p.id,
            "isValid": failures.is_empty(),
            "validationFailures": failures
                .iter()
                .map(|m| ValidationFailure::error("", m).to_plain_json())
                .collect::<Vec<_>>(),
        }));
    }
    let status = if ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    Ok((status, Json(results)).into_response())
}
