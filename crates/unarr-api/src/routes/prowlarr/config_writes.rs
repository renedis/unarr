//! Writing Prowlarr's settings pages other than General
//! (`UiConfigController`, `DevelopmentConfigController`,
//! `DownloadClientConfigController`, milestone 5e). General goes through
//! the host settings' handler the personalities share.

use axum::extract::State;
use axum::response::Response;
use axum::Json;
use serde_json::{json, Value};
use unarr_core::store;
use unarr_core::validation::ValidationFailure;

use super::system;
use crate::error::{ApiError, ApiResult};
use crate::routes::settings_writes::{
    accepted, host_overrides, object, save_config, save_host_overrides, Kind,
};
use crate::state::AppState;

/// The languages `GetLocalizationOptions` offers, by their value.
fn language_offered(value: &str) -> bool {
    let options: Value = serde_json::from_str(include_str!(
        "../../../schemas/prowlarr/localization-options.json"
    ))
    .unwrap_or(Value::Null);
    options
        .as_array()
        .into_iter()
        .flatten()
        .any(|o| o["value"].as_str() == Some(value))
}

/// `PUT /config/ui/{id}`: the language must be one Prowlarr offers; the
/// theme lives with the host settings.
pub async fn ui(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    let language = body["uiLanguage"].as_str().unwrap_or("");
    let mut failures = Vec::from_iter(ValidationFailure::empty_text("UILanguage", &body, "uiLanguage"));
    for f in &mut failures {
        f.error_message = "The UI Language value cannot be empty".into();
    }
    if !language_offered(language) {
        failures.push(ValidationFailure::bare("UILanguage", "Invalid UI Language value"));
    }
    if !failures.is_empty() {
        return Err(ApiError::ValidationPlain(failures));
    }
    use Kind::*;
    save_config(
        &state,
        &body,
        &[
            ("firstDayOfWeek", Int),
            ("calendarWeekColumnHeader", Str),
            ("shortDateFormat", Str),
            ("longDateFormat", Str),
            ("timeFormat", Str),
            ("showRelativeDates", Bool),
            ("enableColorImpairedMode", Bool),
        ],
    )
    .await?;
    // `UILanguage` is stored under that name.
    let language = language.to_string();
    state
        .db()
        .call(move |c| store::config::set_config(c, "uilanguage", &language))
        .await?;
    if let Some(theme) = body.get("theme").and_then(Value::as_str) {
        let mut overrides = host_overrides(&state).await?;
        overrides.insert("theme".into(), json!(theme));
        save_host_overrides(&state, overrides).await?;
    }
    let Json(out) = system::config_ui(State(state)).await?;
    Ok(accepted(out))
}

/// `PUT /config/development/{id}`: the console's log level lives in
/// `config.xml`, the indexers' answers logged in the database.
pub async fn development(State(state): State<AppState>, Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    save_config(&state, &body, &[("logIndexerResponse", Kind::Bool)]).await?;
    if let Some(level) = body.get("consoleLogLevel").and_then(Value::as_str) {
        let mut overrides = host_overrides(&state).await?;
        overrides.insert("consoleLogLevel".into(), json!(level));
        save_host_overrides(&state, overrides).await?;
    }
    let Json(out) = system::config_development(State(state)).await?;
    Ok(accepted(out))
}

/// `PUT /config/downloadclient/{id}`: the resource has nothing to save.
pub async fn download_client(Json(body): Json<Value>) -> ApiResult<Response> {
    object(&body)?;
    Ok(accepted(system::config_download_client().await.0))
}
