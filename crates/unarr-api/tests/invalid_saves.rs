//! What the originals refuse to save, and what they keep of the tags they
//! are sent. Each refusal also leaves what was stored as it was.

use std::path::Path;

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::Db;
use unarr_core::Personality::{self, Lidarr, Prowlarr, Radarr, Sonarr};

const API_KEY: &str = "0123456789abcdef0123456789abcdef";
const ALL: [Personality; 4] = [Sonarr, Radarr, Lidarr, Prowlarr];

/// The application on its fixture.
fn state(personality: Personality) -> AppState {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(personality.app_name().to_lowercase());
    let db = Db::open_in_memory_for(personality).unwrap();
    let legacy = dir.join(personality.legacy_db_file());
    match personality {
        Sonarr => unarr_import::sonarr::import(&legacy, &db).map(|_| ()),
        Radarr => unarr_import::radarr::import(&legacy, &db).map(|_| ()),
        Lidarr => unarr_import::lidarr::import(&legacy, &db).map(|_| ()),
        Prowlarr => unarr_import::prowlarr::import(&legacy, &db).map(|_| ()),
    }
    .expect("import fixture");
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), personality.default_port()).unwrap();
    let app_data = std::env::temp_dir().join(format!("unarr_invalid_saves_{}", std::process::id()));
    AppState::new(
        personality,
        db,
        Settings::from_host_config(host, personality),
        RuntimeInfo::detect(app_data),
        LogBuffer::new(),
    )
}

async fn send(state: &AppState, method: &str, path: &str, body: &Value) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("{}/{path}", state.personality().api_prefix()))
        .header("X-Api-Key", API_KEY)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn get(state: &AppState, path: &str) -> Value {
    let (status, body) = send(state, "GET", path, &Value::Null).await;
    assert_eq!(status, 200, "{path}: {body}");
    body
}

/// The first of a list, or the one there is.
fn first(shown: &Value) -> Value {
    shown.as_array().map_or(shown, |list| &list[0]).clone()
}

/// `resource` saved, over itself and (where the resource can be created)
/// as a new one: both refused with `text`, and nothing stored.
async fn refused(state: &AppState, path: &str, resource: &Value, text: &str) {
    let app = state.personality().app_name();
    let before = get(state, path).await;
    let mut requests = vec![("PUT", format!("{path}/{}", resource["id"]), resource.clone())];
    let creates = !path.starts_with("config/")
        && !matches!(
            path,
            "qualitydefinition" | "episodefile?seriesId=3" | "moviefile?movieId=1"
        );
    if creates {
        let mut new = resource.clone();
        new.as_object_mut().unwrap().remove("id");
        new["name"] = json!("A new one");
        requests.push(("POST", path.to_string(), new));
    }
    for (method, url, body) in requests {
        let (status, answer) = send(state, method, &url, &body).await;
        assert_eq!(status, 400, "{app} {method} {url}: {answer}");
        assert!(
            answer.to_string().contains(text),
            "{app} {method} {url}: {answer}"
        );
    }
    assert_eq!(get(state, path).await, before, "{app} {path}");
}

#[tokio::test]
async fn a_body_that_is_not_the_resource_stores_nothing() {
    for personality in ALL {
        let state = state(personality);
        let mut paths = vec!["customfilter", "tag", "notification"];
        paths.extend(match personality {
            Radarr => &["movie"][..],
            Lidarr => &["album", "artist"][..],
            _ => &[],
        });
        for path in paths {
            let before = get(&state, path).await;
            for (body, text) in [
                (Value::Null, "A non-empty request body is required."),
                (json!([]), "could not be converted"),
                (json!("text"), "could not be converted"),
            ] {
                for (method, url) in [("POST", path.to_string()), ("PUT", format!("{path}/1"))] {
                    // Radarr's collections are not created.
                    if (method, path) == ("POST", "collection") {
                        continue;
                    }
                    let (status, answer) = send(&state, method, &url, &body).await;
                    let case = format!("{} {method} {url} {body}: {answer}", personality.app_name());
                    assert_eq!(status, 400, "{case}");
                    assert!(answer.to_string().contains(text), "{case}");
                }
            }
            assert_eq!(get(&state, path).await, before, "{}", personality.app_name());
        }
        // An action that reads a list refuses an object.
        if personality != Prowlarr {
            let (status, _) = send(&state, "PUT", "qualitydefinition/update", &json!({})).await;
            assert_eq!(status, 400);
        }
    }
}

#[tokio::test]
async fn an_unknown_implementation_stores_nothing() {
    for personality in ALL {
        let state = state(personality);
        let mut kinds = vec!["indexer", "downloadclient", "notification"];
        kinds.extend(match personality {
            Prowlarr => &["applications", "indexerProxy"][..],
            // Only Sonarr's metadata can be created here.
            Sonarr => &["importlist", "metadata"][..],
            _ => &["importlist"][..],
        });
        for kind in kinds {
            let mut resource = get(&state, &format!("{kind}/schema")).await[0].clone();
            resource["name"] = json!("A new one");
            resource["implementation"] = json!("NoSuchThing");
            // One that is off is saved without a test.
            for key in ["enable", "enabled", "enableRss", "enableAutomaticSearch"] {
                resource[key] = json!(false);
            }
            for (key, value) in [("appProfileId", 1), ("priority", 1), ("qualityProfileId", 1)] {
                resource[key] = json!(value);
            }
            let before = get(&state, kind).await;
            let (status, answer) = send(&state, "POST", kind, &resource).await;
            let case = format!("{} {kind}: {answer}", personality.app_name());
            // The original's own answer, recorded, for a metadata consumer.
            let expected = if kind == "metadata" { 500 } else { 400 };
            assert_eq!(status, expected, "{case}");
            // The same over a stored one.
            if let Some(stored) = before.as_array().unwrap().first() {
                let mut stored = stored.clone();
                stored["implementation"] = json!("NoSuchThing");
                let url = format!("{kind}/{}?forceSave=true", stored["id"]);
                let (status, answer) = send(&state, "PUT", &url, &stored).await;
                assert_eq!(status, 400, "{} {url}: {answer}", personality.app_name());
            }
            assert_eq!(get(&state, kind).await, before, "{case}");
        }
    }
}

#[tokio::test]
async fn a_value_past_a_limit_of_the_original_stores_nothing() {
    let int = "could not be converted to System.Int32";
    let cases: &[(Personality, &str, &str, Value, &str)] = &[
        (
            Radarr,
            "indexer",
            "/priority",
            json!(51),
            "must be between 1 and 50. You entered 51.",
        ),
        (
            Lidarr,
            "indexer",
            "/priority",
            json!(0),
            "must be between 1 and 50. You entered 0.",
        ),
        (
            Radarr,
            "downloadclient",
            "/priority",
            json!(51),
            "must be between 1 and 50",
        ),
        (
            Lidarr,
            "downloadclient",
            "/priority",
            json!(-1),
            "must be between 1 and 50",
        ),
        (
            Prowlarr,
            "downloadclient",
            "/priority",
            json!(51),
            "must be between 1 and 50",
        ),
        (
            Sonarr,
            "indexer",
            "/downloadClientId",
            json!(-1),
            "Download Client does not exist",
        ),
        (
            Radarr,
            "indexer",
            "/downloadClientId",
            json!(-1),
            "Download Client does not exist",
        ),
        (
            Sonarr,
            "indexer",
            "/downloadClientId",
            json!(3_000_000_000_i64),
            int,
        ),
        (
            Sonarr,
            "qualityprofile",
            "/minUpgradeFormatScore",
            json!(0),
            "must be greater than or equal to '1'",
        ),
        (
            Radarr,
            "qualityprofile",
            "/minUpgradeFormatScore",
            json!(0),
            "must be greater than or equal to '1'",
        ),
        (
            Sonarr,
            "qualityprofile",
            "/items/0/quality/id",
            json!(-1),
            "Must contain all qualities",
        ),
        (
            Radarr,
            "qualityprofile",
            "/items/0/quality/id",
            json!(-1),
            "Must contain all qualities",
        ),
        (Lidarr, "qualityprofile", "/cutoff", json!(3_000_000_000_i64), int),
        (
            Radarr,
            "qualityprofile",
            "/language/id",
            json!(9999),
            "does not match a known language",
        ),
        (
            Sonarr,
            "qualitydefinition",
            "/minSize",
            json!(-1),
            "must be greater than or equal to '0'",
        ),
        (
            Sonarr,
            "qualitydefinition",
            "/maxSize",
            json!(1001),
            "must be less than or equal to '1000'",
        ),
        (
            Radarr,
            "qualitydefinition",
            "/maxSize",
            json!(2001),
            "must be less than or equal to '2000'",
        ),
        (
            Sonarr,
            "qualitydefinition",
            "/quality/id",
            json!(-1),
            "does not match a known quality",
        ),
        (
            Lidarr,
            "qualitydefinition",
            "/quality/id",
            json!(9999),
            "does not match a known quality",
        ),
        (
            Lidarr,
            "metadataprofile",
            "/primaryAlbumTypes/0/albumType/id",
            json!(99),
            "known album type",
        ),
        (
            Lidarr,
            "metadataprofile",
            "/releaseStatuses/0/releaseStatus/id",
            json!(-1),
            "known album type",
        ),
        (
            Sonarr,
            "config/ui",
            "/uiLanguage",
            json!(9999),
            "Invalid UI Language value",
        ),
        (
            Lidarr,
            "config/ui",
            "/uiLanguage",
            json!(9999),
            "Invalid UI Language value",
        ),
        (
            Sonarr,
            "config/host",
            "/trustedNetworks",
            json!("10.0.0.1/8"),
            "Must be a comma separated list",
        ),
        (
            Prowlarr,
            "config/host",
            "/trustedNetworks",
            json!("nowhere"),
            "Must be a comma separated list",
        ),
        (
            Radarr,
            "config/host",
            "/authenticationMethod",
            json!("basic"),
            "'Basic' is no longer supported",
        ),
        (
            Sonarr,
            "config/host",
            "/logSizeLimit",
            json!(11),
            "must be between 1 and 10",
        ),
        (
            Sonarr,
            "episodefile?seriesId=3",
            "/quality/quality/id",
            json!(-1),
            "does not match a known quality",
        ),
        (
            Radarr,
            "moviefile?movieId=1",
            "/quality/quality/id",
            json!(9999),
            "does not match a known quality",
        ),
        (
            Radarr,
            "moviefile?movieId=1",
            "/languages/0/id",
            json!(9999),
            "does not match a known language",
        ),
    ];
    for personality in ALL {
        let state = state(personality);
        for (_, path, field, value, text) in cases.iter().filter(|c| c.0 == personality) {
            let mut resource = first(&get(&state, path).await);
            let at = resource
                .pointer_mut(field)
                .unwrap_or_else(|| panic!("{path} {field}"));
            *at = value.clone();
            refused(&state, path, &resource, text).await;
        }
    }
}

#[tokio::test]
async fn a_condition_the_original_refuses_is_not_saved() {
    // A number as text is the number: Recyclarr and the like send the guides' values.
    let sonarr = state(Sonarr);
    let format = json!({
        "name": "Italian",
        "specifications": [{
            "name": "Italian", "implementation": "LanguageSpecification", "negate": false, "required": false,
            "fields": [{"name": "value", "value": "5"}],
        }],
    });
    let (status, answer) = send(&sonarr, "POST", "customformat", &format).await;
    assert_eq!(status, 201, "{answer}");
    for (personality, path, implementation, fields, text) in [
        (
            Sonarr,
            "customformat",
            "LanguageSpecification",
            json!([{"name": "value", "value": 9999}]),
            "Invalid Language condition value",
        ),
        (
            Sonarr,
            "customformat",
            "NoSuchSpecification",
            json!([]),
            "NoSuchSpecification",
        ),
        (
            Radarr,
            "customformat",
            "NoSuchSpecification",
            json!([]),
            "NoSuchSpecification",
        ),
        (
            Lidarr,
            "autotagging",
            "NoSuchSpecification",
            json!([]),
            "NoSuchSpecification",
        ),
        (
            Sonarr,
            "autotagging",
            "SeriesTypeSpecification",
            json!([{"name": "value", "value": 9999}]),
            "range of values which does not include",
        ),
    ] {
        let state = state(personality);
        let body = json!({
            "name": "A new one",
            "tags": [1],
            "specifications": [{
                "name": "One", "implementation": implementation, "negate": false, "required": false, "fields": fields,
            }],
        });
        let before = get(&state, path).await;
        let (status, answer) = send(&state, "POST", path, &body).await;
        assert_eq!(status, 400, "{path} {implementation}: {answer}");
        assert!(
            answer.to_string().contains(text),
            "{path} {implementation}: {answer}"
        );
        assert_eq!(get(&state, path).await, before);
    }
}

/// A limit is checked on save: what an existing database holds is read.
#[tokio::test]
async fn a_value_stored_before_its_limit_is_still_read() {
    let state = state(Radarr);
    state
        .db()
        .call(|c| {
            c.execute(
                "UPDATE providers SET attributes = json_set(attributes, '$.priority', 99) WHERE kind = 'indexer'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    assert_eq!(get(&state, "indexer").await[0]["priority"], 99);
}

#[tokio::test]
async fn the_largest_log_size_is_saved() {
    for personality in ALL {
        let state = state(personality);
        let mut host = get(&state, "config/host").await;
        assert_eq!(host["logSizeLimit"], 1);
        // The fixture's `*` is no host name.
        host["allowedHosts"] = json!("");
        host["logSizeLimit"] = json!(10);
        let (status, answer) = send(&state, "PUT", "config/host/1", &host).await;
        assert_eq!(status, 202, "{answer}");
        assert_eq!(answer["logSizeLimit"], 10, "{}", personality.app_name());
        assert_eq!(get(&state, "config/host").await["logSizeLimit"], 10);
    }
}

#[tokio::test]
async fn a_repeated_tag_is_kept_once_and_an_unknown_one_too() {
    for personality in ALL {
        let state = state(personality);
        let mut paths = vec!["notification", "indexer"];
        paths.extend(match personality {
            Sonarr => &["series", "delayprofile", "releaseprofile"][..],
            Radarr => &["releaseprofile"][..],
            Lidarr => &["releaseprofile"][..],
            Prowlarr => &["applications", "indexerProxy"][..],
        });
        for path in paths {
            let shown = get(&state, path).await;
            // The first delay profile takes no tags.
            let Some(mut resource) = shown.as_array().unwrap().iter().last().cloned() else {
                continue;
            };
            for key in [
                "enable",
                "enableRss",
                "enableAutomaticSearch",
                "enableInteractiveSearch",
            ] {
                if resource[key].is_boolean() {
                    resource[key] = json!(false);
                }
            }
            resource["tags"] = json!([1, 99999, 1]);
            let url = format!("{path}/{}?forceSave=true", resource["id"]);
            let (status, answer) = send(&state, "PUT", &url, &resource).await;
            let case = format!("{} {url}: {answer}", personality.app_name());
            assert!(matches!(status, 200 | 202), "{status} {case}");
            assert_eq!(answer["tags"], json!([1, 99999]), "{case}");
        }
    }
    // Two tables of the originals have no column for tags.
    for (personality, path) in [(Sonarr, "metadata/1"), (Prowlarr, "downloadclient/1")] {
        let state = state(personality);
        let mut resource = get(&state, path).await;
        resource["enable"] = json!(false);
        resource["tags"] = json!([1]);
        let (status, answer) = send(&state, "PUT", &format!("{path}?forceSave=true"), &resource).await;
        assert_eq!(status, 202, "{path}: {answer}");
        assert_eq!(get(&state, path).await["tags"], json!([]), "{path}");
    }
}

#[tokio::test]
async fn the_delete_of_an_id_no_row_has_is_refused() {
    for personality in ALL {
        let state = state(personality);
        for path in ["tag", "customfilter", "indexer", "notification", "downloadclient"] {
            for (id, expected) in [("0", 400), ("-1", 400), ("2147483648", 404)] {
                let (status, answer) = send(&state, "DELETE", &format!("{path}/{id}"), &Value::Null).await;
                let case = format!("{} {path}/{id}: {answer}", personality.app_name());
                assert_eq!(status, expected, "{case}");
                if expected == 400 {
                    assert!(
                        answer.to_string().contains(&format!("{id} is not a valid ID")),
                        "{case}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_large_number_is_refused_only_where_the_original_reads_an_int() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let mut tag = json!({ "label": "large", "savedAt": 1_735_000_000_000_i64 });
        let (status, answer) = send(&state, "POST", "tag", &tag).await;
        assert_eq!(status, 201, "{app}: {answer}");
        tag["label"] = json!("larger");
        tag["id"] = json!(3_000_000_000_i64);
        let (status, answer) = send(&state, "POST", "tag", &tag).await;
        assert_eq!(status, 400, "{app}: {answer}");
        assert!(answer["errors"]["$.id"].is_array(), "{app}: {answer}");
    }
}
