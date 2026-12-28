//! The auto tagging rules of Radarr and Lidarr through the API: applied to a
//! movie when it is saved, edited in bulk and refreshed, to an artist when it
//! is refreshed alone (`MovieService.UpdateTags`,
//! `RefreshArtistService.UpdateTags`).

use std::path::Path;
use std::time::Duration;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::Db;
use unarr_core::Personality::{self, Lidarr, Radarr};

/// The application on its fixture, its metadata server a mock.
async fn state(personality: Personality, mock: &unarr_mock::Mock) -> AppState {
    let name = personality.app_name().to_lowercase();
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(&name);
    let db = Db::open_in_memory_for(personality).unwrap();
    let legacy = dir.join(personality.legacy_db_file());
    match personality {
        Lidarr => unarr_import::lidarr::import(&legacy, &db).map(|_| ()),
        _ => unarr_import::radarr::import(&legacy, &db).map(|_| ()),
    }
    .expect("import fixture");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), personality.default_port()).unwrap();
    let app_data = std::env::temp_dir().join(format!("unarr_auto_tagging_{name}_{}", std::process::id()));
    std::fs::create_dir_all(app_data.join("logs")).unwrap();
    let mut runtime = RuntimeInfo::detect(app_data.clone());
    runtime.media_cover_dir = app_data.join("MediaCover");
    let settings = Settings::from_host_config(host, personality);
    let state = AppState::new(personality, db, settings, runtime, LogBuffer::new());
    state.set_metadata_upstreams(unarr_core::metadata::Upstreams::mock(&mock.url()));
    state.start_runtime().await.expect("the runtime");
    state
}

async fn send(state: &AppState, method: &str, path: &str, body: &Value) -> Value {
    let request = Request::builder()
        .method(method)
        .uri(format!("{}/{path}", state.personality().api_prefix()))
        .header("X-Api-Key", "0123456789abcdef0123456789abcdef")
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    let answer = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    assert!(status.is_success(), "{method} {path}: {status} {answer}");
    answer
}

/// A rule that gives a new tag where the condition holds and takes it away
/// where it does not. Returns the tag.
async fn rule(state: &AppState, label: &str, condition: &str, fields: Value) -> i64 {
    let tag = send(state, "POST", "tag", &json!({"label": label})).await["id"].clone();
    let rule = json!({
        "name": label, "tags": [tag], "removeTagsAutomatically": true,
        "specifications": [{"name": label, "implementation": condition, "fields": fields}],
    });
    send(state, "POST", "autotagging", &rule).await;
    tag.as_i64().unwrap()
}

async fn has(state: &AppState, path: &str, tag: i64) -> bool {
    let shown = send(state, "GET", path, &Value::Null).await;
    shown["tags"].as_array().unwrap().contains(&json!(tag))
}

async fn refresh(state: &AppState, command: Value) {
    send(state, "POST", "command", &command).await;
    let runtime = state.commands().unwrap().clone();
    tokio::time::timeout(Duration::from_secs(60), runtime.wait_idle())
        .await
        .expect("the refresh ends within a minute");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_movie_gets_its_tags_when_saved_edited_and_refreshed() {
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .unwrap();
    let state = state(Radarr, &mock).await;
    // The four movies the metadata server knows, and one it does not.
    let few = "DELETE FROM movies WHERE id NOT IN (1, 5, 116, 125, 186)";
    state.db().call(move |c| Ok(c.execute(few, [])?)).await.unwrap();
    let movie = send(&state, "GET", "movie/5", &Value::Null).await;
    assert_eq!(movie["year"], 2023);
    let years = json!([{"name": "min", "value": 2023}, {"name": "max", "value": 2023}]);
    let tag = rule(&state, "of-2023", "YearSpecification", years).await;
    assert!(
        !has(&state, "movie/5", tag).await,
        "a new rule waits for the next change"
    );

    let saved = send(&state, "PUT", "movie/5", &movie).await;
    assert!(has(&state, "movie/5", tag).await, "{saved}");
    let edit = json!({"movieIds": [5], "tags": [tag], "applyTags": "remove"});
    let edited = send(&state, "PUT", "movie/editor", &edit).await;
    assert!(
        has(&state, "movie/5", tag).await,
        "the rule still holds: {edited}"
    );

    refresh(&state, json!({"name": "RefreshMovie", "movieIds": []})).await;
    let after = send(&state, "GET", "movie", &Value::Null).await;
    for movie in after.as_array().unwrap() {
        let tagged = movie["tags"].as_array().unwrap().contains(&json!(tag));
        assert_eq!(
            tagged,
            movie["year"] == 2023,
            "{} ({})",
            movie["title"],
            movie["year"]
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_artist_gets_its_tags_when_refreshed() {
    let mock = unarr_mock::Mock::start(unarr_mock::fixtures_dir(), 0)
        .await
        .unwrap();
    let state = state(Lidarr, &mock).await;
    let genres = json!([{"name": "value", "value": ["indie rock"]}]);
    let tag = rule(&state, "indie", "GenreSpecification", genres).await;
    let artist = send(&state, "GET", "artist/27", &Value::Null).await;
    send(&state, "PUT", "artist/27", &artist).await;
    assert!(!has(&state, "artist/27", tag).await, "an edit applies no rule");
    refresh(&state, json!({"name": "RefreshArtist", "artistIds": [27]})).await;
    assert!(has(&state, "artist/27", tag).await);

    // Every artist, those not due included.
    refresh(&state, json!({"name": "RefreshArtist", "artistIds": []})).await;
    let after = send(&state, "GET", "artist", &Value::Null).await;
    for artist in after.as_array().unwrap() {
        let tagged = artist["tags"].as_array().unwrap().contains(&json!(tag));
        let indie = artist["genres"]
            .as_array()
            .unwrap()
            .contains(&json!("Indie Rock"));
        assert_eq!(tagged, indie, "{}", artist["artistName"]);
    }
}
