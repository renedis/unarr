//! Prowlarr's deletes and saves that must be refused, and what is stored
//! after them. The answers are those recorded from Prowlarr 3.2.1.5871.
//! The delete of a tag is shared code: the other applications' is here too.

use axum::body::Body;
use axum::http::Request;
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;
use unarr_api::{AppState, LogBuffer, RuntimeInfo, Settings};
use unarr_core::model::{Provider, ProviderKind};
use unarr_core::{store, Db, Personality};
use unarr_mock::{fixtures_dir, API_KEY};

/// EZTV, a Cardigann indexer of the fixture.
const EZTV: i64 = 21;

/// Prowlarr on the fixture, without the applications: a save would sync them.
async fn prowlarr() -> AppState {
    let dir = fixtures_dir().join("prowlarr");
    let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
    unarr_import::prowlarr::import(&dir.join("prowlarr.db"), &db).expect("import fixture");
    db.call(|c| {
        for p in store::providers::list_providers(c, ProviderKind::Application)?.iter().skip(1) {
            store::providers::delete_provider(c, ProviderKind::Application, p.id)?;
        }
        c.execute(
            "UPDATE providers SET attributes = json_set(attributes, '$.syncLevel', 'disabled') WHERE kind = 'application'",
            [],
        )?;
        Ok(())
    })
    .await
    .unwrap();
    let host = unarr_import::config_xml::read(&dir.join("config.xml"), 9696).expect("config.xml");
    AppState::new(
        Personality::Prowlarr,
        db,
        Settings::from_host_config(host, Personality::Prowlarr),
        RuntimeInfo::detect(dir),
        LogBuffer::new(),
    )
}

async fn send(state: &AppState, method: &str, path: &str, body: Value) -> (u16, Value) {
    let version = match state.personality() {
        Personality::Sonarr | Personality::Radarr => "v3",
        Personality::Lidarr | Personality::Prowlarr => "v1",
    };
    let response = unarr_api::router(state.clone())
        .oneshot(
            Request::builder()
                .method(method)
                .uri(format!("/api/{version}/{path}"))
                .header("X-Api-Key", API_KEY)
                .header("content-type", "application/json")
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status().as_u16();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (status, serde_json::from_slice(&bytes).unwrap_or(Value::Null))
}

async fn set_definition_file(state: &AppState, file: Option<&'static str>) {
    state
        .db()
        .call(move |c| {
            let mut p = store::providers::get_provider(c, ProviderKind::Indexer, EZTV)?.expect("EZTV");
            let settings = p.settings.as_object_mut().expect("settings");
            match file {
                Some(f) => settings.insert("definitionFile".into(), json!(f)),
                None => settings.remove("definitionFile"),
            };
            store::providers::update_provider(c, &p)?;
            Ok(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn a_tag_is_deleted_unless_something_uses_it() {
    let state = prowlarr().await;
    for (kind, label) in [
        (ProviderKind::Notification, "of-a-notification"),
        (ProviderKind::Indexer, "of-an-indexer"),
        (ProviderKind::IndexerProxy, "of-a-proxy"),
        (ProviderKind::Application, "of-an-application"),
    ] {
        let (_, tag) = send(&state, "POST", "tag", json!({ "label": label })).await;
        let id = tag["id"].as_i64().expect("the new tag");
        let db = state.db();
        let tagged = move |on: bool| {
            db.call(move |c| {
                let mut p = store::providers::list_providers(c, kind)?.remove(0);
                p.tags.retain(|t| *t != id);
                if on {
                    p.tags.push(id);
                }
                store::providers::update_provider(c, &p)?;
                Ok(())
            })
        };
        tagged(true).await.unwrap();
        let (status, body) = send(&state, "DELETE", &format!("tag/{id}"), Value::Null).await;
        assert_eq!(status, 409, "{label}: {body}");
        assert_eq!(
            body["message"],
            format!("Tag with ID {id} '{label}' cannot be deleted since it's still in use")
        );
        assert_eq!(
            send(&state, "GET", &format!("tag/{id}"), Value::Null).await.0,
            200
        );

        tagged(false).await.unwrap();
        let (status, body) = send(&state, "DELETE", &format!("tag/{id}"), Value::Null).await;
        assert_eq!((status, body), (200, Value::Null), "{label}");
        assert_eq!(
            send(&state, "GET", &format!("tag/{id}"), Value::Null).await.0,
            404
        );
    }
    let (status, body) = send(&state, "DELETE", "tag/9999", Value::Null).await;
    assert_eq!(status, 404);
    assert_eq!(body["message"], "Tag with ID 9999 does not exist");
}

#[tokio::test]
async fn the_other_applications_delete_a_tag_by_their_own_tables() {
    for (personality, table) in [
        (Personality::Sonarr, "series"),
        (Personality::Radarr, "movies"),
        (Personality::Lidarr, "artists"),
    ] {
        let name = format!("{personality:?}");
        let db = Db::open_in_memory_for(personality).unwrap();
        let config = fixtures_dir().join(name.to_lowercase()).join("config.xml");
        let host = unarr_import::config_xml::read(&config, personality.default_port()).expect("config.xml");
        let settings = Settings::from_host_config(host, personality);
        let runtime = RuntimeInfo::detect(std::env::temp_dir());
        let state = AppState::new(personality, db, settings, runtime, LogBuffer::new());
        let (_, tag) = send(&state, "POST", "tag", json!({"label": "used"})).await;
        let used = tag["id"].as_i64().expect("the new tag");
        let (_, tag) = send(&state, "POST", "tag", json!({"label": "free"})).await;
        let free = tag["id"].as_i64().expect("the new tag");
        state
            .db()
            .call(move |c| {
                store::providers::insert_provider(
                    c,
                    &Provider {
                        kind: ProviderKind::Notification,
                        id: 1,
                        name: "Webhook".into(),
                        implementation: "Webhook".into(),
                        config_contract: "WebhookSettings".into(),
                        settings: json!({}),
                        tags: vec![used],
                        attributes: json!({}),
                    },
                )?;
                Ok(())
            })
            .await
            .unwrap();
        let delete = |id: i64| {
            let state = state.clone();
            async move { send(&state, "DELETE", &format!("tag/{id}"), Value::Null).await.0 }
        };
        assert_eq!(delete(used).await, 409, "{name}");
        assert_eq!(delete(free).await, 200, "{name}");
        assert_eq!(delete(free).await, 404, "{name}");
        // What cannot be read is an error, not a tag that is not there.
        state
            .db()
            .call(move |c| Ok(c.execute_batch(&format!("PRAGMA foreign_keys = OFF; DROP TABLE {table}"))?))
            .await
            .unwrap();
        assert_eq!(delete(used).await, 500, "{name}");
    }
}

#[tokio::test]
async fn a_cardigann_indexer_without_its_definition_is_not_saved() {
    let state = prowlarr().await;
    let path = format!("indexer/{EZTV}");
    let (_, good) = send(&state, "GET", &path, Value::Null).await;
    let (_, before) = send(&state, "GET", "indexer", Value::Null).await;
    let with_file = |file: Option<Value>| {
        let mut fields = good["fields"].as_array().expect("fields").clone();
        fields.retain(|f| f["name"] != "definitionFile");
        if let Some(value) = file {
            fields.push(json!({"name": "definitionFile", "value": value}));
        }
        json!(fields)
    };
    let null_key = "Value cannot be null. (Parameter 'fileKey')";
    let null_reference = "Object reference not set to an instance of an object.";
    // The fields sent, whether the file is blank, and what a save answers.
    let cases = [
        (Value::Null, false, null_reference),
        (json!([]), true, null_key),
        (with_file(None), true, null_key),
        (with_file(Some(Value::Null)), true, null_key),
        (with_file(Some(json!("  "))), true, null_key),
        (with_file(Some(json!("nosuch"))), false, null_key),
        (
            json!([{"name": "definitionFile", "value": "nosuch"}]),
            false,
            null_key,
        ),
    ];
    for (fields, blank, message) in cases {
        for enable in [false, true] {
            for method in ["PUT", "POST"] {
                let mut body = good.clone();
                body["enable"] = json!(enable);
                body["fields"] = fields.clone();
                if fields.is_null() {
                    body.as_object_mut().unwrap().remove("fields");
                }
                let target = if method == "POST" {
                    body["id"] = json!(0);
                    body["name"] = json!("Another");
                    "indexer?forceSave=true".to_string()
                } else {
                    format!("{path}?forceSave=true")
                };
                let (status, answer) = send(&state, method, &target, body).await;
                let case = format!("{method}, enable {enable}, {fields}: {answer}");
                if fields.is_null() && method == "POST" {
                    assert_eq!(status, 400, "{case}");
                    assert_eq!(answer[0]["propertyName"], "Fields", "{case}");
                } else if blank && enable {
                    assert_eq!(status, 400, "{case}");
                    assert_eq!(answer[0]["propertyName"], "DefinitionFile", "{case}");
                } else {
                    assert_eq!(status, 500, "{case}");
                    assert_eq!(answer["message"], message, "{case}");
                }
                let (_, after) = send(&state, "GET", "indexer", Value::Null).await;
                assert_eq!(after, before, "{case}");
            }
        }
    }
}

#[tokio::test]
async fn an_indexer_stored_without_its_definition_leaves_the_others_listed() {
    let state = prowlarr().await;
    let path = format!("indexer/{EZTV}");
    let (_, good) = send(&state, "GET", &path, Value::Null).await;
    let (_, before) = send(&state, "GET", "indexer", Value::Null).await;
    for file in [None, Some(""), Some("nosuch")] {
        set_definition_file(&state, file).await;
        let (status, list) = send(&state, "GET", "indexer", Value::Null).await;
        assert_eq!(status, 200, "{file:?}");
        let names = |l: &Value| -> Vec<Value> {
            l.as_array()
                .expect("a list")
                .iter()
                .map(|i| i["name"].clone())
                .collect()
        };
        assert_eq!(names(&list), names(&before), "{file:?}");
        assert_eq!(send(&state, "GET", &path, Value::Null).await.0, 404, "{file:?}");

        // The bulk edit is refused whole, the good indexer with the broken one.
        let bulk = json!({"ids": [1, EZTV], "priority": 49});
        assert_eq!(send(&state, "PUT", "indexer/bulk", bulk).await.0, 500, "{file:?}");
        assert_eq!(
            send(&state, "GET", "indexer", Value::Null).await.1,
            list,
            "{file:?}"
        );

        // A save that names the definition repairs it.
        let (status, saved) = send(&state, "PUT", &format!("{path}?forceSave=true"), good.clone()).await;
        assert_eq!(status, 202, "{file:?}: {saved}");
        assert_eq!(
            send(&state, "GET", "indexer", Value::Null).await.1,
            before,
            "{file:?}"
        );
    }
    set_definition_file(&state, None).await;
    assert_eq!(send(&state, "DELETE", &path, Value::Null).await.0, 200);
}
