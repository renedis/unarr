//! Prowlarr's history and the statistics drawn from it
//! (`HistoryController`, `IndexerStatsController`).

use std::collections::HashSet;

use axum::extract::State;
use axum::http::Uri;
use axum::Json;
use serde_json::{json, Map, Value};
use unarr_core::model::{Protocol, ProviderKind};
use unarr_core::store;
use unarr_core::store::prowlarr::{HistoryEventType, HistoryFilter, HistoryRow};
use unarr_core::time;

use crate::error::ApiResult;
use crate::query::Params;
use crate::resources::PagingResource;
use crate::state::AppState;

/// `HistoryResource`: the row as the original keeps it; a null download id
/// is left out, as the original's serializer leaves out nulls.
pub fn history_resource(h: &HistoryRow) -> Value {
    let mut out = Map::new();
    out.insert("id".into(), json!(h.id));
    out.insert("indexerId".into(), json!(h.indexer_id));
    out.insert(
        "date".into(),
        json!(h.instant().map(time::format_utc).unwrap_or_default()),
    );
    if let Some(id) = &h.download_id {
        out.insert("downloadId".into(), json!(id));
    }
    out.insert("successful".into(), json!(h.successful));
    out.insert("eventType".into(), json!(h.event().as_str()));
    out.insert("data".into(), json!(h.data));
    Value::Object(out)
}

/// `HistoryEventType`'s names, by number, as ASP.NET binds the enum.
const EVENT_TYPES: &[&str] = &[
    "unknown",
    "releaseGrabbed",
    "indexerQuery",
    "indexerRss",
    "indexerAuth",
    "indexerInfo",
];

/// `GET /history`: a page by date, newest first unless asked otherwise.
pub async fn history(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<PagingResource<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = crate::query::Binder::new(&p, state.personality());
    let paging = b.paging(&["date"], "date");
    // `[FromQuery(Name = "eventType")] int[] eventTypes, bool? successful,
    // string downloadId, [FromQuery] int[] indexerIds`.
    let event_types = b.ints("eventType");
    let successful = b.nullable_bool("successful");
    let indexer_ids = b.ints("indexerIds");
    b.finish()?;
    let filter = HistoryFilter {
        event_types,
        successful,
        download_id: p
            .get("downloadId")
            .filter(|v| !v.trim().is_empty())
            .map(str::to_string),
        indexer_ids,
    };
    let descending = paging.descending;
    let (offset, limit) = (paging.offset(), paging.page_size);
    let (rows, total) = state
        .db()
        .call(move |c| store::prowlarr::history_page(c, &filter, descending, offset, limit))
        .await?;
    let records = rows.iter().map(history_resource).collect();
    Ok(Json(PagingResource::new(&paging, total, records)))
}

/// `GET /history/since?date=&eventType=`.
pub async fn history_since(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = crate::query::Binder::new(&p, state.personality());
    let since = b.time_or_min("date");
    let event = b.enum_value("eventType", EVENT_TYPES);
    b.finish()?;
    let rows = state
        .db()
        .call(move |c| store::prowlarr::history_since(c, since, event))
        .await?;
    Ok(Json(rows.iter().map(history_resource).collect()))
}

/// `GET /history/indexer?indexerId=&eventType=&limit=`.
pub async fn history_indexer(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Vec<Value>>> {
    let p = Params::from_uri(&uri);
    let mut b = crate::query::Binder::new(&p, state.personality());
    let indexer = b.int("indexerId").unwrap_or(0);
    let event = b.enum_value("eventType", EVENT_TYPES);
    let limit = b.int("limit");
    b.finish()?;
    let rows = state
        .db()
        .call(move |c| store::prowlarr::history_of_indexer(c, indexer, event, limit))
        .await?;
    Ok(Json(rows.iter().map(history_resource).collect()))
}

/// `CalculateAverageElapsedTime`: the mean of the positive `elapsedTime`
/// of the answers not served from the cache, truncated.
fn average_elapsed(rows: &[&HistoryRow]) -> i64 {
    let times: Vec<i64> = rows
        .iter()
        .filter(|h| h.data_value("cached") != Some("1"))
        .filter_map(|h| h.data_value("elapsedTime").and_then(|v| v.parse::<i64>().ok()))
        .filter(|&t| t > 0)
        .collect();
    if times.is_empty() {
        0
    } else {
        (times.iter().map(|&t| t as f64).sum::<f64>() / times.len() as f64) as i64
    }
}

/// Groups in the order their first row comes, as LINQ's `GroupBy` keeps them.
fn group_by<'a, K: PartialEq + Clone>(
    rows: impl Iterator<Item = &'a HistoryRow>,
    key: impl Fn(&HistoryRow) -> K,
) -> Vec<(K, Vec<&'a HistoryRow>)> {
    let mut groups: Vec<(K, Vec<&HistoryRow>)> = Vec::new();
    for row in rows {
        let k = key(row);
        match groups.iter_mut().find(|(g, _)| *g == k) {
            Some((_, members)) => members.push(row),
            None => groups.push((k, vec![row])),
        }
    }
    groups
}

/// What `IndexerStatisticsService` counts of a group: queries (searches
/// and RSS fetches) and grabs.
fn queries_and_grabs(rows: &[&HistoryRow]) -> (i64, i64) {
    rows.iter().fold((0, 0), |(q, g), h| match h.event() {
        HistoryEventType::IndexerRss | HistoryEventType::IndexerQuery => (q + 1, g),
        HistoryEventType::ReleaseGrabbed => (q, g + 1),
        _ => (q, g),
    })
}

/// `GET /indexerstats?startDate=&endDate=&indexers=&protocols=&tags=`.
pub async fn indexer_stats(State(state): State<AppState>, uri: Uri) -> ApiResult<Json<Value>> {
    let p = Params::from_uri(&uri);
    let start = p.time("startDate");
    let end = p.time("endDate").unwrap_or_else(|| state.now());
    let indexers = state
        .db()
        .call(|c| store::providers::list_providers(c, ProviderKind::Indexer))
        .await?;
    let mut ids: Vec<i64> = indexers.iter().map(|i| i.id).collect();
    if let Some(protocols) = p.get("protocols").filter(|v| !v.trim().is_empty()) {
        // `Enum.TryParse` of each, a name that is no protocol being Unknown.
        let wanted: HashSet<Protocol> = protocols
            .split(',')
            .map(|v| {
                let v = v.trim();
                match v {
                    "1" => Protocol::Usenet,
                    "2" => Protocol::Torrent,
                    _ => Protocol::ALL
                        .iter()
                        .copied()
                        .find(|p| p.as_str().eq_ignore_ascii_case(v))
                        .unwrap_or(Protocol::Unknown),
                }
            })
            .collect();
        // Every indexer's resource built once, off the async workers.
        let definitions = state.prowlarr_definitions();
        let all = indexers.clone();
        let protocols = tokio::task::spawn_blocking(move || definitions.protocols(&all))
            .await
            .map_err(anyhow::Error::from)?;
        ids.retain(|id| protocols.get(id).is_some_and(|p| wanted.contains(p)));
    }
    if let Some(tags) = p.get("tags").filter(|v| !v.trim().is_empty()) {
        let tags: Vec<i64> = tags.split(',').filter_map(|t| t.trim().parse().ok()).collect();
        ids.retain(|id| {
            indexers
                .iter()
                .find(|i| i.id == *id)
                .is_some_and(|i| i.tags.iter().any(|t| tags.contains(t)))
        });
    }
    if let Some(chosen) = p.get("indexers").filter(|v| !v.trim().is_empty()) {
        let chosen: Vec<i64> = chosen.split(',').filter_map(|t| t.trim().parse().ok()).collect();
        ids.retain(|id| chosen.contains(id));
    }
    let rows = state
        .db()
        .call(move |c| store::prowlarr::history_between(c, start, end))
        .await?;
    let ids: HashSet<i64> = ids.into_iter().collect();
    let filtered: Vec<&HistoryRow> = rows.iter().filter(|h| ids.contains(&h.indexer_id)).collect();

    let mut indexer_stats = Vec::new();
    for (indexer_id, mut events) in group_by(filtered.iter().copied(), |h| h.indexer_id) {
        let Some(indexer) = indexers.iter().find(|i| i.id == indexer_id) else {
            continue;
        };
        events.sort_by(|a, b| a.date.cmp(&b.date).then(a.id.cmp(&b.id)));
        let searches: Vec<&HistoryRow> = events
            .iter()
            .copied()
            .filter(|h| {
                matches!(
                    h.event(),
                    HistoryEventType::IndexerRss | HistoryEventType::IndexerQuery
                )
            })
            .collect();
        let grabs: Vec<&HistoryRow> = events
            .iter()
            .copied()
            .filter(|h| h.event() == HistoryEventType::ReleaseGrabbed)
            .collect();
        let mut counts = [0i64; 8];
        for h in &events {
            let failed = !h.successful as i64;
            let (n, f) = match h.event() {
                HistoryEventType::IndexerQuery => (0, 1),
                HistoryEventType::IndexerAuth => (2, 3),
                HistoryEventType::ReleaseGrabbed => (4, 5),
                HistoryEventType::IndexerRss => (6, 7),
                _ => continue,
            };
            counts[n] += 1;
            counts[f] += failed;
        }
        indexer_stats.push(json!({
            "indexerId": indexer_id,
            "indexerName": indexer.name,
            "averageResponseTime": average_elapsed(&searches),
            "averageGrabResponseTime": average_elapsed(&grabs),
            "numberOfQueries": counts[0],
            "numberOfFailedQueries": counts[1],
            "numberOfAuthQueries": counts[2],
            "numberOfFailedAuthQueries": counts[3],
            "numberOfGrabs": counts[4],
            "numberOfFailedGrabs": counts[5],
            "numberOfRssQueries": counts[6],
            "numberOfFailedRssQueries": counts[7],
        }));
    }
    let not_auth = || {
        filtered
            .iter()
            .copied()
            .filter(|h| h.event() != HistoryEventType::IndexerAuth)
    };
    let user_agents: Vec<Value> = group_by(not_auth(), |h| h.data_value("source").unwrap_or("").to_string())
        .into_iter()
        .map(|(agent, events)| {
            let (queries, grabs) = queries_and_grabs(&events);
            json!({"userAgent": agent, "numberOfQueries": queries, "numberOfGrabs": grabs})
        })
        .collect();
    let hosts: Vec<Value> = group_by(not_auth(), |h| h.data_value("host").unwrap_or("").to_string())
        .into_iter()
        .map(|(host, events)| {
            let (queries, grabs) = queries_and_grabs(&events);
            json!({"host": host, "numberOfQueries": queries, "numberOfGrabs": grabs})
        })
        .collect();
    Ok(Json(json!({
        "indexers": indexer_stats,
        "userAgents": user_agents,
        "hosts": hosts,
    })))
}
