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
async fn sonarrs_delete_of_an_unknown_quality_profile_passes() {
    let state = state(Sonarr);
    let before = get(&state, "qualityprofile").await;
    let (status, answer) = send(&state, "DELETE", "qualityprofile/999999", &Value::Null).await;
    assert_eq!(status, 200, "{answer}");
    assert_eq!(get(&state, "qualityprofile").await, before);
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

/// The same, with the body as it is written.
async fn send_text(state: &AppState, method: &str, path: &str, body: String) -> (u16, Value) {
    let request = Request::builder()
        .method(method)
        .uri(format!("{}/{path}", state.personality().api_prefix()))
        .header("X-Api-Key", API_KEY)
        .header("content-type", "application/json")
        .header("content-length", body.len())
        .body(Body::from(body))
        .unwrap();
    let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

#[tokio::test]
async fn a_value_of_another_type_stores_nothing() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let mut cases = vec![
            ("downloadclient", "priority", json!("abc"), "System.Int32"),
            ("downloadclient", "priority", json!(1.5), "System.Int32"),
            ("downloadclient", "priority", Value::Null, "System.Int32"),
            ("downloadclient", "enable", json!("x"), "System.Boolean"),
            ("downloadclient", "name", json!(5), "System.String"),
            ("downloadclient", "tags", json!(["x"]), "System.Int32"),
            ("indexer", "priority", json!("abc"), "System.Int32"),
            (
                "notification",
                "fields",
                json!({}),
                "System.Collections.Generic.List",
            ),
            ("config/host", "port", json!("abc"), "System.Int32"),
            ("config/host", "port", json!(1.5), "System.Int32"),
            ("config/host", "enableSsl", json!("x"), "System.Boolean"),
            (
                "config/host",
                "authenticationMethod",
                json!("x"),
                "AuthenticationType",
            ),
        ];
        cases.extend(match personality {
            Prowlarr => vec![("config/ui", "firstDayOfWeek", json!("x"), "System.Int32")],
            _ => vec![
                ("indexer", "enableRss", json!("x"), "System.Boolean"),
                (
                    "config/mediamanagement",
                    "recycleBinCleanupDays",
                    json!(1.5),
                    "System.Int32",
                ),
                ("config/mediamanagement", "fileDate", json!("x"), "FileDate"),
                ("config/indexer", "rssSyncInterval", json!(1.5), "System.Int32"),
            ],
        });
        // A text in Lidarr.
        if personality != Lidarr {
            cases.push(("downloadclient", "protocol", json!("x"), "DownloadProtocol"));
        }
        for (path, key, value, kind) in cases {
            let before = get(&state, path).await;
            let mut resource = first(&before);
            resource[key] = value.clone();
            let url = format!("{path}/{}?forceSave=true", resource["id"]);
            let (status, answer) = send(&state, "PUT", &url, &resource).await;
            let case = format!("{app} {path} {key} {value}: {answer}");
            assert_eq!(status, 400, "{case}");
            assert_eq!(
                answer["title"], "One or more validation errors occurred.",
                "{case}"
            );
            let (member, messages) = answer["errors"].as_object().unwrap().iter().next().unwrap();
            assert!(member.starts_with(&format!("$.{key}")), "{case}");
            assert!(messages[0].as_str().unwrap().contains(kind), "{case}");
            assert_eq!(get(&state, path).await, before, "{case}");
        }
    }
}

#[tokio::test]
async fn an_item_is_not_saved_without_what_it_needs() {
    for (personality, path, keys) in [
        (Sonarr, "series", &["qualityProfileId"][..]),
        (Radarr, "movie", &["qualityProfileId"]),
        (Lidarr, "artist", &["qualityProfileId", "metadataProfileId"]),
    ] {
        let state = state(personality);
        let before = get(&state, path).await;
        for key in keys {
            for value in [None, Some(Value::Null), Some(json!("x")), Some(json!(0))] {
                let mut item = first(&before);
                match &value {
                    Some(value) => item[*key] = value.clone(),
                    None => drop(item.as_object_mut().unwrap().remove(*key)),
                }
                let (status, answer) = send(&state, "PUT", &format!("{path}/{}", item["id"]), &item).await;
                let case = format!("{} {path} {key} {value:?}: {answer}", personality.app_name());
                assert_eq!(status, 400, "{case}");
                assert_eq!(get(&state, path).await, before, "{case}");
            }
        }
    }
}

#[tokio::test]
async fn a_provider_is_not_saved_without_its_fields() {
    for personality in ALL {
        let state = state(personality);
        for path in ["downloadclient", "indexer", "notification"] {
            let before = get(&state, path).await;
            for value in [None, Some(Value::Null)] {
                let mut resource = first(&before);
                match &value {
                    Some(value) => resource["fields"] = value.clone(),
                    None => drop(resource.as_object_mut().unwrap().remove("fields")),
                }
                let url = format!("{path}/{}?forceSave=true", resource["id"]);
                let (status, answer) = send(&state, "PUT", &url, &resource).await;
                let case = format!("{} {path} {value:?}: {answer}", personality.app_name());
                // The original's own answer, for Prowlarr's indexers.
                let expected = if (personality, path) == (Prowlarr, "indexer") {
                    500
                } else {
                    400
                };
                assert_eq!(status, expected, "{case}");
                assert_eq!(get(&state, path).await, before, "{case}");
            }
        }
    }
}

/// Lidarr's condition on "monitored" has no fields, so none are missed.
#[tokio::test]
async fn a_condition_without_fields_of_its_own_needs_none() {
    let state = state(Lidarr);
    let tag = json!({
        "name": "Monitored",
        "tags": [1],
        "specifications": [{"name": "Monitored", "implementation": "MonitoredSpecification"}],
    });
    let (status, answer) = send(&state, "POST", "autotagging", &tag).await;
    assert_eq!(status, 201, "{answer}");
    let tag = json!({
        "name": "Genre",
        "tags": [1],
        "specifications": [{"name": "Genre", "implementation": "GenreSpecification"}],
    });
    let (status, answer) = send(&state, "POST", "autotagging", &tag).await;
    assert_eq!(status, 400, "{answer}");
}

/// Names in any case, a number as a text, an enum by its number, and a comma
/// after the last member: all of it is saved as the same.
#[tokio::test]
async fn what_model_binding_accepts_is_saved() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let client = first(&get(&state, "downloadclient").await);
        let mut wanted = client.clone();
        wanted["priority"] = json!(7);
        wanted["name"] = json!("Another");
        let mut sent = client.clone();
        let members = sent.as_object_mut().unwrap();
        for key in ["priority", "name", "protocol"] {
            members.remove(key);
        }
        members.insert("PRIORITY".into(), json!("7"));
        members.insert("Name".into(), json!("Another"));
        // A text in Lidarr.
        let protocol = match (personality, client["protocol"].as_str()) {
            (Lidarr, _) => client["protocol"].clone(),
            (_, Some("usenet")) => json!(1),
            _ => json!("Torrent"),
        };
        members.insert("Protocol".into(), protocol);
        let text = sent.to_string();
        let text = format!("{},}}", text.strip_suffix('}').unwrap());
        let url = format!("downloadclient/{}?forceSave=true", client["id"]);
        let (status, answer) = send_text(&state, "PUT", &url, text).await;
        assert_eq!(status, 202, "{app}: {answer}");
        assert_eq!(first(&get(&state, "downloadclient").await), wanted, "{app}");
    }
}

/// `SaveConfigDictionary` passes over what is null.
#[tokio::test]
async fn a_text_that_is_null_keeps_the_setting() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let mut ui = get(&state, "config/ui").await;
        ui["shortDateFormat"] = json!("YYYY-MM-DD");
        let url = format!("config/ui/{}", ui["id"]);
        assert_eq!(send(&state, "PUT", &url, &ui).await.0, 202, "{app}");
        ui["shortDateFormat"] = Value::Null;
        ui["longDateFormat"] = json!("dddd, D MMMM YYYY");
        assert_eq!(send(&state, "PUT", &url, &ui).await.0, 202, "{app}");
        let after = get(&state, "config/ui").await;
        assert_eq!(after["shortDateFormat"], "YYYY-MM-DD", "{app}");
        assert_eq!(after["longDateFormat"], "dddd, D MMMM YYYY", "{app}");
    }
}

/// What a command reads is not looked up, but its ids are ints.
#[tokio::test]
async fn a_command_with_an_id_past_an_int_is_refused() {
    let state = state(Sonarr);
    let ids =
        json!({ "name": "RefreshSeries", "seriesIds": [1, 3_000_000_000_i64], "size": 3_000_000_000_i64 });
    let (status, answer) = send(&state, "POST", "command", &ids).await;
    assert_eq!(status, 400, "{answer}");
    assert!(answer["errors"]["$.seriesIds[1]"].is_array(), "{answer}");
}

/// What the originals' tables have no null for, and a release profile whose
/// terms are neither a list nor a text.
#[tokio::test]
async fn a_row_is_not_saved_without_what_its_table_needs() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let filter = json!({ "type": "x", "label": "Mine", "filters": [{ "Key": "a", "value": [1] }] });
        let (status, answer) = send(&state, "POST", "customfilter", &filter).await;
        assert_eq!(status, 201, "{app}: {answer}");
        assert_eq!(answer["filters"], json!([{ "key": "a", "value": [1] }]), "{app}");
        send(&state, "POST", "tag", &json!({ "label": "mine" })).await;
        let mut cases = vec![
            ("customfilter", "type", 409),
            ("customfilter", "label", 409),
            ("tag", "label", 400),
        ];
        if personality != Prowlarr {
            cases.push(("qualitydefinition", "title", 409));
        }
        for (path, key, expected) in cases {
            let before = get(&state, path).await;
            let mut resource = first(&before);
            resource[key] = Value::Null;
            let url = format!("{path}/{}", resource["id"]);
            let (status, answer) = send(&state, "PUT", &url, &resource).await;
            assert_eq!(status, expected, "{app} {path} {key}: {answer}");
            assert_eq!(get(&state, path).await, before, "{app} {path} {key}");
        }
    }
    let state = state(Sonarr);
    let mut profile =
        json!({ "enabled": true, "required": "one, two", "ignored": [], "indexerId": 0, "tags": [] });
    let (status, answer) = send(&state, "POST", "releaseprofile", &profile).await;
    assert_eq!(status, 201, "{answer}");
    assert_eq!(answer["required"], json!(["one", "two"]));
    profile["required"] = json!({});
    let (status, answer) = send(&state, "POST", "releaseprofile", &profile).await;
    assert_eq!(status, 400, "{answer}");
}

/// A query value the action's parameter cannot read is a 400 that names it.
#[tokio::test]
async fn a_query_value_that_cannot_be_read_is_refused() {
    for (personality, requests) in [
        (
            Sonarr,
            &[
                ("series?tvdbId=1.5", "tvdbId", "The value '1.5' is not valid."),
                (
                    "series?includeSeasonImages=1",
                    "includeSeasonImages",
                    "The value '1' is not valid.",
                ),
                ("episode?seriesId=zz", "seriesId", "The value 'zz' is not valid."),
                (
                    "history/series?seriesId=1&eventType=99",
                    "eventType",
                    "The value '99' is invalid.",
                ),
                ("rename?seriesId=", "seriesId", "The value '' is invalid."),
                (
                    "queue/details?episodeIds=1,2",
                    "episodeIds",
                    "The value '1,2' is not valid.",
                ),
                (
                    "config/naming/examples?renameEpisodes=zz",
                    "RenameEpisodes",
                    "The value 'zz' is not valid for RenameEpisodes.",
                ),
            ][..],
        ),
        (
            Radarr,
            &[
                (
                    "movie?tmdbId=99999999999",
                    "tmdbId",
                    "The value '99999999999' is not valid.",
                ),
                ("moviefile?movieId=zz", "movieId", "The value 'zz' is not valid."),
                (
                    "calendar?unmonitored=zz",
                    "unmonitored",
                    "The value 'zz' is not valid.",
                ),
                (
                    "history/movie?movieId=1&eventType=2",
                    "eventType",
                    "The value '2' is invalid.",
                ),
            ][..],
        ),
        (
            Lidarr,
            &[
                (
                    "filesystem?includeFiles=",
                    "includeFiles",
                    "The value '' is invalid.",
                ),
                ("history/artist?artistId=", "artistId", "The value '' is invalid."),
            ][..],
        ),
        (
            Prowlarr,
            &[
                (
                    "indexerstats?startDate=2026-02-30",
                    "startDate",
                    "The value '2026-02-30' is not valid.",
                ),
                (
                    "search?limit=zz",
                    "limit",
                    "The value 'zz' is not valid for Limit.",
                ),
                (
                    "indexer/1/newznab?t=caps&season=zz",
                    "season",
                    "The value 'zz' is not valid for season.",
                ),
            ][..],
        ),
    ] {
        let state = state(personality);
        for (path, field, message) in requests {
            let (status, answer) = send(&state, "GET", path, &Value::Null).await;
            assert_eq!(status, 400, "{path}: {answer}");
            assert_eq!(answer["errors"], json!({ *field: [message] }), "{path}");
        }
    }
    // What can be read still is, however it is written.
    let state = state(Sonarr);
    let one = get(&state, "episode?seriesId=1&seasonNumber=1&includeImages=true").await;
    assert_ne!(one, json!([]));
    assert_eq!(
        get(
            &state,
            "episode?SERIESID=%201&seasonNumber=0x1&includeImages=TRUE&other=zz"
        )
        .await,
        one
    );
}

/// An `id` that is null or a text is refused; one removed or 0 is the path's.
#[tokio::test]
async fn the_id_of_a_resource() {
    for (personality, paths) in [
        (Sonarr, &["series", "episode?seriesId=1", "tag", "indexer"][..]),
        (Radarr, &["movie", "moviefile?movieId=1", "tag", "indexer"][..]),
        (Lidarr, &["artist", "indexer"][..]),
        (Prowlarr, &["tag", "appprofile"][..]),
    ] {
        let state = state(personality);
        for path in paths {
            let app = personality.app_name();
            let before = get(&state, path).await;
            let mut resource = first(&before);
            let url = format!("{}/{}", path.split('?').next().unwrap(), resource["id"]);
            for bad in [Value::Null, json!("abc")] {
                resource["id"] = bad;
                let (status, answer) = send(&state, "PUT", &url, &resource).await;
                assert_eq!(status, 400, "{app} {url}: {answer}");
                assert!(answer["errors"]["$.id"].is_array(), "{app} {url}: {answer}");
                assert_eq!(get(&state, path).await, before, "{app} {url}");
            }
            if ["indexer", "movie", "artist"].contains(path) {
                continue; // a save tests the first, and needs the runtime for the others
            }
            resource["id"] = json!(0);
            let (status, answer) = send(&state, "PUT", &url, &resource).await;
            assert_eq!(status, 202, "{app} {url} with id 0: {answer}");
            resource.as_object_mut().unwrap().remove("id");
            let (status, answer) = send(&state, "PUT", &url, &resource).await;
            assert_eq!(status, 202, "{app} {url} without an id: {answer}");
        }
    }
}

/// The library's folders are not on this machine.
#[tokio::test]
async fn a_manual_import_of_a_folder_that_is_not_there() {
    for (personality, one) in [(Sonarr, "seriesId=1"), (Radarr, "movieId=1")] {
        let state = state(personality);
        let (status, answer) = send(&state, "GET", &format!("manualimport?{one}"), &Value::Null).await;
        assert_eq!(status, 500, "{answer}");
        let message = answer["message"].as_str().unwrap();
        assert!(
            message.starts_with("Could not find a part of the path '/"),
            "{message}"
        );
        let (status, answer) = send(&state, "GET", "manualimport?folder=zz", &Value::Null).await;
        assert_eq!(status, 500, "{answer}");
        assert_eq!(get(&state, "manualimport?folder=/not/there").await, json!([]));
    }
}

/// What is created is named in `Location`, under the application's own API.
#[tokio::test]
async fn the_location_of_what_is_created() {
    for (personality, path) in [
        (Lidarr, "metadata"),
        (Lidarr, "downloadclient"),
        (Prowlarr, "appprofile"),
    ] {
        let state = state(personality);
        let mut new = first(&get(&state, path).await);
        new.as_object_mut().unwrap().remove("id");
        new["name"] = json!("A new one");
        new["enable"] = json!(false);
        let request = Request::builder()
            .method("POST")
            .uri(format!("{}/{path}?forceSave=true", personality.api_prefix()))
            .header("X-Api-Key", API_KEY)
            .header("content-type", "application/json")
            .body(Body::from(new.to_string()))
            .unwrap();
        let response = unarr_api::router(state.clone()).oneshot(request).await.unwrap();
        assert_eq!(response.status(), 201, "{path}");
        let location = response.headers()["location"].to_str().unwrap().to_string();
        assert!(location.contains(&format!("/api/v1/{path}/")), "{location}");
    }
}

/// The Discover page takes the movies of the lists in use alone: the
/// fixture's list has settings that do not validate.
#[tokio::test]
async fn the_movies_of_a_list_that_is_not_in_use_are_not_shown() {
    let state = state(Radarr);
    assert_eq!(get(&state, "importlist/movie").await, json!([]));
    let valid = |c: &mut rusqlite::Connection| {
        use unarr_core::{model::ProviderKind, store::providers};
        let mut list = providers::get_provider(c, ProviderKind::ImportList, 1)?.unwrap();
        list.settings["listId"] = json!("top250");
        providers::update_provider(c, &list)
    };
    state.db().call_blocking(valid).unwrap();
    assert_eq!(
        get(&state, "importlist/movie").await.as_array().unwrap().len(),
        88
    );
}

#[tokio::test]
async fn a_folder_is_listed_as_the_originals_list_it() {
    let state = state(Lidarr);
    let dir = std::env::temp_dir().join(format!("unarr_listing_{}", std::process::id()));
    std::fs::create_dir_all(dir.join("etc")).unwrap();
    std::fs::create_dir_all(dir.join(".hidden")).unwrap();
    std::fs::create_dir_all(dir.join("@eaDir")).unwrap();
    std::os::unix::fs::symlink(dir.join("etc"), dir.join("link")).unwrap();
    std::os::unix::fs::symlink(dir.join("nothing"), dir.join("broken")).unwrap();
    let dir = dir.to_str().unwrap();
    let names = |shown: &Value| -> Vec<String> {
        let folders = shown["directories"].as_array().unwrap();
        folders
            .iter()
            .map(|d| d["name"].as_str().unwrap().to_string())
            .collect()
    };
    let shown = get(&state, &format!("filesystem?path={dir}/")).await;
    assert_eq!(names(&shown), [".hidden", "etc", "link"]);
    let files = get(&state, &format!("filesystem?path={dir}/&includeFiles=true")).await;
    assert_eq!(files["files"][0]["name"], "broken");
    // What is being typed: the folder it is in, there or not.
    assert_eq!(get(&state, &format!("filesystem?path={dir}/li")).await, shown);
    let typed = get(
        &state,
        &format!("filesystem?path={dir}/li&allowFoldersWithoutTrailingSlashes=true"),
    )
    .await;
    assert_eq!(typed, shown);
    let root = get(&state, "filesystem").await;
    assert!(names(&root).contains(&"etc".to_string()), "{root}");
    assert!(root.get("parent").is_none());
    std::fs::remove_dir_all(dir).unwrap();
}

/// A field of a provider's settings, by the type it has there: the original
/// reads a number out of anything, and fails on the rest.
#[tokio::test]
async fn a_field_of_another_type_stores_nothing() {
    for personality in ALL {
        let state = state(personality);
        let app = personality.app_name();
        let before = get(&state, "downloadclient").await;
        let client = first(&before);
        let url = format!("downloadclient/{}?forceSave=true", client["id"]);
        let with = |name: &str, value: Value| {
            let mut client = client.clone();
            let fields = client["fields"].as_array_mut().unwrap();
            let field = fields.iter_mut().find(|f| f["name"] == name).unwrap();
            field["value"] = value;
            client
        };
        for (name, value, kind) in [
            ("host", json!(5), "System.String"),
            ("host", json!(true), "System.String"),
            ("useSsl", json!("true"), "System.Boolean"),
            ("useSsl", json!({}), "System.Boolean"),
        ] {
            let (status, answer) = send(&state, "PUT", &url, &with(name, value.clone())).await;
            let case = format!("{app} {name} {value}: {answer}");
            assert_eq!(status, 400, "{case}");
            assert!(
                answer[0]["errorMessage"].as_str().unwrap().contains(kind),
                "{case}"
            );
            assert_eq!(get(&state, "downloadclient").await, before, "{case}");
        }
        let (status, answer) = send(&state, "PUT", &url, &with("port", json!("8081"))).await;
        assert_eq!(status, 202, "{app}: {answer}");
        let after = first(&get(&state, "downloadclient").await);
        let port = after["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "port");
        assert_eq!(port.unwrap()["value"], 8081, "{app}");
        // A null breaks the rules of a client that is on. One that is off has
        // none: no null is stored, it is the default when it is read again.
        let before = get(&state, "downloadclient").await;
        let mut client = with("host", Value::Null);
        client["enable"] = json!(true);
        let (status, answer) = send(&state, "PUT", &url, &client).await;
        assert_eq!(status, 400, "{app}: {answer}");
        assert_eq!(answer[0]["propertyName"], "Host", "{app}: {answer}");
        assert_eq!(get(&state, "downloadclient").await, before, "{app}");
        client["enable"] = json!(false);
        let (status, answer) = send(&state, "PUT", &url, &client).await;
        assert_eq!(status, 202, "{app}: {answer}");
        client["name"] = json!("Another");
        client["id"] = json!(0);
        let (status, answer) = send(&state, "POST", "downloadclient?forceSave=true", &client).await;
        assert_eq!(status, 201, "{app}: {answer}");
        let fields = answer["fields"].as_array().unwrap();
        let host = fields.iter().find(|f| f["name"] == "host");
        assert_eq!(host.unwrap()["value"], "localhost", "{app}");
        let after = first(&get(&state, "downloadclient").await);
        let host = after["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "host");
        assert_eq!(host.unwrap()["value"], "localhost", "{app}");
    }
}

/// Prowlarr's indexers, whose settings are not in the recorded schemas.
#[tokio::test]
async fn an_indexer_of_prowlarr_has_its_settings_by_type() {
    let state = state(Prowlarr);
    let before = get(&state, "indexer").await;
    let indexer = first(&before);
    let url = format!("indexer/{}?forceSave=true", indexer["id"]);
    let with = |name: &str, value: Value| {
        let mut indexer = indexer.clone();
        let fields = indexer["fields"].as_array_mut().unwrap();
        fields.retain(|f| f["name"] != name);
        fields.push(json!({"name": name, "value": value}));
        indexer
    };
    let (status, answer) = send(&state, "PUT", &url, &with("baseUrl", json!(5))).await;
    assert_eq!(status, 400, "{answer}");
    assert_eq!(answer[0]["propertyName"], "BaseUrl", "{answer}");
    assert_eq!(get(&state, "indexer").await, before);
    for (sent, held) in [
        (json!("1"), json!(1)),
        (json!("x"), json!(0)),
        (Value::Null, json!(0)),
    ] {
        let (status, answer) = send(
            &state,
            "PUT",
            &url,
            &with("baseSettings.limitsUnit", sent.clone()),
        )
        .await;
        assert_eq!(status, 202, "{sent}: {answer}");
        let after = first(&get(&state, "indexer").await);
        let unit = after["fields"]
            .as_array()
            .unwrap()
            .iter()
            .find(|f| f["name"] == "baseSettings.limitsUnit");
        assert_eq!(unit.unwrap()["value"], held, "{sent}");
    }
    // One of the application's own classes, sent without some of its fields.
    let all = get(&state, "indexer").await;
    let mut all = all.as_array().unwrap().iter();
    let mut newznab = all.find(|i| i["implementation"] == "Newznab").unwrap().clone();
    let fields = newznab["fields"].as_array_mut().unwrap();
    fields.retain(|f| f["name"] != "apiPath" && f["name"] != "vipExpiration");
    fields.push(json!({"name": "notASetting", "value": 1}));
    let url = format!("indexer/{}?forceSave=true", newznab["id"]);
    let (status, answer) = send(&state, "PUT", &url, &newznab).await;
    assert_eq!(status, 202, "{answer}");
    let value = |name: &str| {
        let mut fields = answer["fields"].as_array().unwrap().iter();
        fields.find(|f| f["name"] == name).map(|f| &f["value"])
    };
    assert_eq!(value("apiPath"), Some(&json!("/api")), "{answer}");
    assert_eq!(value("vipExpiration"), Some(&json!("")), "{answer}");
    assert_eq!(value("notASetting"), None, "{answer}");
}

/// A refused save: the property and the message of each failure, in order.
async fn failures(state: &AppState, method: &str, path: &str, body: &Value) -> Vec<(String, String)> {
    let (status, answer) = send(state, method, path, body).await;
    assert_eq!(status, 400, "{path}: {answer}");
    let text = |f: &Value, key: &str| f[key].as_str().unwrap_or_default().to_string();
    let list = answer.as_array().unwrap_or_else(|| panic!("{path}: {answer}"));
    list.iter()
        .map(|f| (text(f, "propertyName"), text(f, "errorMessage")))
        .collect()
}

/// `failures` as they are compared.
fn listed(expected: &[(&str, &str)]) -> Vec<(String, String)> {
    expected
        .iter()
        .map(|(property, message)| (property.to_string(), message.to_string()))
        .collect()
}

/// Every rule that fails is reported, not only the first of a property.
#[tokio::test]
async fn every_rule_that_fails_is_reported() {
    let sonarr = state(Sonarr);
    assert_eq!(
        failures(&sonarr, "PUT", "config/naming/1", &json!({"id": 1})).await,
        listed(&[
            (
                "StandardEpisodeFormat",
                "'Standard Episode Format' must not be empty."
            ),
            (
                "StandardEpisodeFormat",
                "Must contain season and episode numbers OR Original Title"
            ),
            ("DailyEpisodeFormat", "'Daily Episode Format' must not be empty."),
            (
                "DailyEpisodeFormat",
                "Must contain Air Date OR Season and Episode OR Original Title"
            ),
            ("AnimeEpisodeFormat", "'Anime Episode Format' must not be empty."),
            (
                "AnimeEpisodeFormat",
                "Must contain Absolute Episode number OR Season and Episode OR Original Title"
            ),
            ("SeriesFolderFormat", "'Series Folder Format' must not be empty."),
            ("SeasonFolderFormat", "'Season Folder Format' must not be empty."),
            (
                "SpecialsFolderFormat",
                "'Specials Folder Format' must not be empty."
            ),
        ])
    );
    // A pattern passes what was not sent, and not a text without it.
    let mut naming = get(&sonarr, "config/naming").await;
    naming["seriesFolderFormat"] = json!(" ");
    assert_eq!(
        failures(&sonarr, "PUT", "config/naming/1", &naming).await,
        listed(&[
            ("SeriesFolderFormat", "'Series Folder Format' must not be empty."),
            ("SeriesFolderFormat", "Must contain series title"),
        ])
    );
    assert_eq!(
        failures(&state(Radarr), "PUT", "config/naming/1", &json!({"id": 1})).await,
        listed(&[
            (
                "StandardMovieFormat",
                "'Standard Movie Format' must not be empty."
            ),
            (
                "StandardMovieFormat",
                "Must contain either movie title and release year OR Original Title/Filename"
            ),
            ("MovieFolderFormat", "'Movie Folder Format' must not be empty."),
            (
                "MovieFolderFormat",
                "Must not contain deprecated tokens derived from file properties: {tokens}"
            ),
            ("MovieFolderFormat", "Must contain movie title"),
        ])
    );
    for personality in [Sonarr, Radarr, Lidarr] {
        let state = state(personality);
        let mut profile = first(&get(&state, "qualityprofile").await);
        profile["items"] = Value::Null;
        let path = format!("qualityprofile/{}", profile["id"]);
        assert_eq!(
            failures(&state, "PUT", &path, &profile).await,
            listed(&[
                ("Cutoff", "Cutoff must be an allowed quality or group"),
                ("Items", "'Items' must not be empty."),
                ("Items", "Must contain at least one allowed quality"),
                ("Items", "Individual qualities should not be named"),
                ("Items", "Groups must contain multiple qualities"),
                ("Items", "Groups must have an ID"),
                ("Items", "Groups must have a unique ID"),
                ("Items", "Qualities can only be used once"),
                ("Items", "Must contain all qualities"),
                ("Items", "Groups must have a name"),
            ])
        );
    }
}

/// The host settings as they can be saved: the fixture allows any host.
async fn host_of(state: &AppState) -> Value {
    let mut host = get(state, "config/host").await;
    host["allowedHosts"] = json!("unarr.test");
    host
}

/// An address or a port the server could not listen on after its restart.
#[tokio::test]
async fn an_address_the_server_cannot_have_is_refused() {
    for personality in ALL {
        let state = state(personality);
        let host = host_of(&state).await;
        for (field, value, message) in [
            (
                "bindAddress",
                json!("nowhere"),
                "Must contain wildcard (*) or a valid IP Address",
            ),
            (
                "bindAddress",
                Value::Null,
                "Must contain wildcard (*) or a valid IP Address",
            ),
            (
                "bindAddress",
                json!("255.255.255.255"),
                "Must contain wildcard (*) or a valid IP Address",
            ),
            (
                "port",
                json!(1024),
                "The specified condition was not met for 'Port'.",
            ),
        ] {
            let mut sent = host.clone();
            sent[field] = value;
            let property = format!("{}{}", field[..1].to_uppercase(), &field[1..]);
            assert_eq!(
                failures(&state, "PUT", "config/host/1", &sent).await,
                listed(&[(&property, message)]),
                "{personality:?} {}",
                sent[field]
            );
        }
        // Nor is what it answers to left out.
        for (hosts, message) in [
            (Value::Null, Some("'Allowed Hosts' must not be empty.")),
            (
                json!("0.0.0.0"),
                matches!(personality, Radarr | Prowlarr)
                    .then_some("0.0.0.0 and [::] are not host names, leave empty to allow all hosts"),
            ),
        ] {
            let mut sent = host.clone();
            sent["allowedHosts"] = hosts;
            let Some(message) = message else { continue };
            assert_eq!(
                failures(&state, "PUT", "config/host/1", &sent).await,
                listed(&[("AllowedHosts", message)]),
                "{personality:?}"
            );
        }
        assert_eq!(host_of(&state).await, host);
        for address in ["localhost", "::1", "*"] {
            let mut sent = host.clone();
            sent["bindAddress"] = json!(address);
            let (status, answer) = send(&state, "PUT", "config/host/1", &sent).await;
            assert_eq!(status, 202, "{personality:?} {address}: {answer}");
        }
    }
}

/// A failure shows the value as it was sent, and none that was not.
#[tokio::test]
async fn a_failure_shows_what_was_sent() {
    let state = state(Radarr);
    for (sent, shown) in [
        (json!({"name": ""}), json!("")),
        (json!({"name": null}), Value::Null),
    ] {
        let (_, answer) = send(&state, "POST", "customformat", &sent).await;
        assert_eq!(answer[0]["attemptedValue"], shown, "{sent}: {answer}");
        let placeholders = &answer[0]["formattedMessagePlaceholderValues"];
        assert_eq!(placeholders["propertyValue"], shown, "{sent}: {answer}");
    }
    let mut host = host_of(&state).await;
    host["backupInterval"] = json!(8);
    let (_, answer) = send(&state, "PUT", "config/host/1", &host).await;
    assert_eq!(
        answer[0]["formattedMessagePlaceholderValues"],
        json!({"from": 1, "to": 7, "value": 8, "propertyName": "Backup Interval", "propertyValue": 8})
    );
}

/// `NotBlank` is two rules, and a text that is there passes the first. A
/// folder that cannot be one is told of like the rest, but when Lidarr looks
/// for it among the root folders.
#[tokio::test]
async fn a_blank_is_told_from_nothing() {
    let sonarr = state(Sonarr);
    let empty = "'Name' must not be empty.";
    for (sent, rules) in [
        (json!({}), 2),
        (json!({"name": ""}), 1),
        (json!({"name": " "}), 1),
    ] {
        let expected = vec![("Name", empty); rules];
        assert_eq!(
            failures(&sonarr, "POST", "command", &sent).await,
            listed(&expected),
            "{sent}"
        );
    }
    let (_, answer) = send(&sonarr, "POST", "series", &json!({"path": " "})).await;
    assert_eq!(answer[1]["propertyName"], "Path", "{answer}");
    assert_eq!(answer[1]["attemptedValue"], " ", "{answer}");
    let lidarr = state(Lidarr);
    let mut folder = first(&get(&lidarr, "rootfolder").await);
    for (path, message) in [
        (Value::Null, "Invalid Path: '{path}'"),
        (json!("x"), "Invalid Path: 'x'"),
    ] {
        folder["path"] = path;
        let id = format!("rootfolder/{}", folder["id"]);
        assert_eq!(
            failures(&lidarr, "PUT", &id, &folder).await,
            listed(&[("Path", message)])
        );
    }
}

/// An album comes with an artist that can be added: the profiles are there
/// and there is a folder for it.
#[tokio::test]
async fn an_album_is_not_added_without_what_it_needs() {
    let state = state(Lidarr);
    let artists = get(&state, "artist").await;
    assert_eq!(
        failures(&state, "POST", "album", &json!({})).await,
        listed(&[
            ("ForeignAlbumId", "'Foreign Album Id' must not be empty."),
            ("Artist", "'Artist' must not be empty."),
        ])
    );
    let mut album = json!({
        "foreignAlbumId": "11111111-2222-3333-4444-555555555555",
        "artist": {"metadataProfileId": 99, "rootFolderPath": "/nowhere"},
    });
    assert_eq!(
        failures(&state, "POST", "album", &album).await,
        listed(&[
            (
                "Artist.ForeignArtistId",
                "'Artist. Foreign Artist Id' must not be empty."
            ),
            (
                "Artist.QualityProfileId",
                "'Artist. Quality Profile Id' must be greater than '0'."
            ),
            ("Artist.MetadataProfileId", "Metadata profile does not exist"),
            ("Artist.RootFolderPath", "Root folder '/nowhere' does not exist"),
        ])
    );
    // One the library has is not added again.
    let known = first(&get(&state, "album").await);
    album["foreignAlbumId"] = known["foreignAlbumId"].clone();
    album["artist"] = first(&artists);
    assert_eq!(
        failures(&state, "POST", "album", &album).await,
        listed(&[("ForeignAlbumId", "This album has already been added.")])
    );
    assert_eq!(get(&state, "artist").await, artists);
}
