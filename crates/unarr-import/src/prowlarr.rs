//! Import of a Prowlarr `prowlarr.db` into Unarr's schema.
//!
//! The twin of [`crate::radarr`] for the personality without media: the
//! tables every original has are read by [`crate::shared`]; here the
//! indexers, applications, indexer proxies, download clients and
//! notifications (each a provider of its kind), their statuses, the app
//! sync profiles, the indexer mappings, the definition versions and the
//! history. A data directory imported in place may also hold the
//! definitions the original fetched (`Definitions/`, `Definitions/Custom/`):
//! [`copy_definitions`] keeps them beside Unarr's database.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use chrono::Utc;
use serde_json::{json, Value};
use unarr_core::model::*;
use unarr_core::store;
use unarr_core::store::provider_status::ProviderStatus;
use unarr_core::store::prowlarr::{
    normalize_history_date, AppSyncProfile, DefinitionVersion, HistoryRow, IndexerMapping,
};
use unarr_core::{time, Db};

use crate::legacy::{
    open_legacy, provider_row as provider, read_library, read_statuses, read_table, skipped_tables,
    write_row, ImportReport,
};
use crate::shared::SharedTables;

/// Oldest migration level accepted: 37 is Prowlarr 1.x's `History.Successful`
/// and `Indexers.DownloadClientId` era, whose tables have every column read
/// here. Only 44 (Prowlarr 3.1.0, the pin) was checked against a real
/// database; the levels in between are best effort, a column a later
/// migration added being defaulted when absent.
pub const MIN_MIGRATION: i64 = 37;
/// Newest migration level the mapping was written against (Prowlarr 3.1.0).
pub const MAX_KNOWN_MIGRATION: i64 = 44;

/// Legacy tables the importer reads. Anything else with rows is logged.
const HANDLED_TABLES: &[&str] = &[
    "Config",
    "Users",
    "Tags",
    "ScheduledTasks",
    "CustomFilters",
    "Indexers",
    "IndexerStatus",
    "IndexerDefinitionVersions",
    "IndexerProxies",
    "Applications",
    "ApplicationStatus",
    "ApplicationIndexerMapping",
    "AppSyncProfiles",
    "DownloadClients",
    "DownloadClientStatus",
    "Notifications",
    "NotificationStatus",
    "History",
    "VersionInfo",
    "sqlite_sequence",
];

/// `ApplicationSyncLevel`, as the API spells it.
fn sync_level(v: i64) -> &'static str {
    match v {
        0 => "disabled",
        1 => "addOnly",
        _ => "fullSync",
    }
}

/// The provider tables, their kinds and the attributes of each kind.
fn read_providers(legacy: &rusqlite::Connection) -> anyhow::Result<Vec<Provider>> {
    let mut providers = read_table(legacy, "Indexers", |r| {
        let attributes = json!({
            "enable": r.flag("Enable", false)?,
            "priority": r.or("Priority", 25)?,
            "added": r.timestamp("Added")?.map(time::format_utc),
            "redirect": r.flag("Redirect", false)?,
            "appProfileId": r.or("AppProfileId", 1)?,
            "downloadClientId": r.or("DownloadClientId", 0)?,
        });
        provider(r, ProviderKind::Indexer, attributes)
    })?;
    providers.extend(read_table(legacy, "Applications", |r| {
        // `ApplicationDefinition.Enable`: an application syncs unless its
        // level is Disabled.
        let level = r.or("SyncLevel", 2)?;
        let attributes = json!({ "syncLevel": sync_level(level), "enable": level != 0 });
        provider(r, ProviderKind::Application, attributes)
    })?);
    providers.extend(read_table(legacy, "IndexerProxies", |r| {
        provider(r, ProviderKind::IndexerProxy, json!({}))
    })?);
    providers.extend(read_table(legacy, "DownloadClients", |r| {
        let attributes = json!({
            "enable": r.flag("Enable", false)?,
            "priority": r.or("Priority", 1)?,
            "categories": r.json_opt("Categories")?.unwrap_or(json!([])),
        });
        provider(r, ProviderKind::DownloadClient, attributes)
    })?);
    providers.extend(read_table(legacy, "Notifications", |r| {
        let mut attributes = serde_json::Map::new();
        for (column, name) in [
            ("OnGrab", "onGrab"),
            ("IncludeManualGrabs", "includeManualGrabs"),
            ("OnHealthIssue", "onHealthIssue"),
            ("IncludeHealthWarnings", "includeHealthWarnings"),
            ("OnHealthRestored", "onHealthRestored"),
            ("OnApplicationUpdate", "onApplicationUpdate"),
        ] {
            attributes.insert(name.into(), json!(r.flag(column, false)?));
        }
        provider(r, ProviderKind::Notification, Value::Object(attributes))
    })?);
    Ok(providers)
}

/// Import `legacy_db` into `db`, replacing nothing: the target must be empty.
pub fn import(legacy_db: &Path, db: &Db) -> anyhow::Result<ImportReport> {
    let legacy = open_legacy(legacy_db).with_context(|| format!("opening {}", legacy_db.display()))?;
    let migration_version: i64 = legacy
        .query_row("SELECT max(Version) FROM VersionInfo", [], |r| r.get(0))
        .context("reading VersionInfo: is this a Prowlarr database?")?;
    let mut report = ImportReport {
        migration_version,
        ..ImportReport::default()
    };
    let has_indexer_proxies: bool = legacy.query_row(
        "SELECT EXISTS (SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'IndexerProxies')",
        [],
        |r| r.get(0),
    )?;
    anyhow::ensure!(
        has_indexer_proxies,
        "{} has no IndexerProxies table: it is not a Prowlarr database",
        legacy_db.display()
    );
    tracing::info!(version = migration_version, "legacy database migration level");
    anyhow::ensure!(
        migration_version >= MIN_MIGRATION,
        "prowlarr.db is at migration {migration_version}, older than {MIN_MIGRATION} which this importer \
         supports; upgrade Prowlarr first"
    );
    if migration_version > MAX_KNOWN_MIGRATION {
        let note = format!(
            "prowlarr.db is at migration {migration_version}, newer than {MAX_KNOWN_MIGRATION} which this \
             importer knows; unknown columns are ignored"
        );
        tracing::warn!("{note}");
        report.notes.push(note);
    }

    // --- read everything first, so a mapping error leaves the target untouched
    let shared = SharedTables::read(&legacy)?;
    let providers = read_providers(&legacy)?;
    let provider_exists =
        |kind: ProviderKind, id: i64| providers.iter().any(|p| p.kind == kind && p.id == id);
    // The release an indexer's last RSS sync saw is the search milestone's
    // to read (5b); the failure state and the login's cookies are kept.
    let indexer_statuses: Vec<(i64, ProviderStatus, Option<String>, Option<String>)> =
        read_table(&legacy, "IndexerStatus", |r| {
            Ok((
                r.req::<i64>("ProviderId")?,
                ProviderStatus {
                    initial_failure: r.timestamp("InitialFailure")?,
                    most_recent_failure: r.timestamp("MostRecentFailure")?,
                    escalation_level: r.or("EscalationLevel", 0)?,
                    disabled_till: r.timestamp("DisabledTill")?,
                    last_rss_sync_release_info: None,
                },
                r.text("Cookies")?,
                r.text("CookiesExpirationDate")?,
            ))
        })?
        .into_iter()
        .filter(|(id, ..)| provider_exists(ProviderKind::Indexer, *id))
        .collect();
    let mut statuses = Vec::new();
    for (table, kind) in [
        ("ApplicationStatus", ProviderKind::Application),
        ("DownloadClientStatus", ProviderKind::DownloadClient),
        ("NotificationStatus", ProviderKind::Notification),
    ] {
        for (id, status) in read_statuses(&legacy, table)? {
            if provider_exists(kind, id) {
                statuses.push((kind, id, status));
            }
        }
    }
    let app_sync_profiles = read_table(&legacy, "AppSyncProfiles", |r| {
        Ok(AppSyncProfile {
            id: r.req("Id")?,
            name: r.req("Name")?,
            enable_rss: r.flag("EnableRss", true)?,
            enable_interactive_search: r.flag("EnableInteractiveSearch", true)?,
            enable_automatic_search: r.flag("EnableAutomaticSearch", true)?,
            minimum_seeders: r.or("MinimumSeeders", 1)?,
        })
    })?;
    let mappings = read_table(&legacy, "ApplicationIndexerMapping", |r| {
        Ok(IndexerMapping {
            id: r.req("Id")?,
            indexer_id: r.req("IndexerId")?,
            app_id: r.req("AppId")?,
            remote_indexer_id: r.req("RemoteIndexerId")?,
            remote_indexer_name: r.text("RemoteIndexerName")?,
        })
    })?;
    let definition_versions = read_table(&legacy, "IndexerDefinitionVersions", |r| {
        Ok(DefinitionVersion {
            id: r.req("Id")?,
            definition_id: r.req("DefinitionId")?,
            file: r.req("File")?,
            sha: r.text("Sha")?,
            last_updated: r.timestamp("LastUpdated")?,
        })
    })?;
    let history = read_library(&legacy, "History", |r| {
        let id: i64 = r.req("Id")?;
        let date: String = r.req("Date")?;
        let data: BTreeMap<String, String> = match r.json_opt("Data")? {
            Some(Value::Object(map)) => map
                .into_iter()
                .map(|(k, v)| {
                    let text = match v {
                        Value::String(s) => s,
                        Value::Null => String::new(),
                        other => other.to_string(),
                    };
                    (k, text)
                })
                .collect(),
            _ => BTreeMap::new(),
        };
        Ok(HistoryRow {
            id,
            indexer_id: r.req("IndexerId")?,
            date: normalize_history_date(&date)
                .ok_or_else(|| anyhow::anyhow!("History {id}: bad date {date:?}"))?,
            data,
            event_type: r.opt("EventType")?,
            download_id: r.text("DownloadId")?,
            successful: r.flag("Successful", true)?,
        })
    })?;

    report.skipped = skipped_tables(&legacy, HANDLED_TABLES)?;
    for (table, rows) in &report.skipped {
        tracing::info!(table, rows, "legacy table not imported");
    }
    let count_kind = |kind: ProviderKind| providers.iter().filter(|p| p.kind == kind).count();
    let count_status = |kind: ProviderKind| statuses.iter().filter(|(k, ..)| *k == kind).count();
    report.counts.extend([
        ("Tags", shared.tags.len()),
        ("CustomFilters", shared.custom_filters.len()),
        ("Users", shared.users.len()),
        ("ScheduledTasks", shared.scheduled_tasks.len()),
        ("Config", shared.config.len()),
        ("Indexers", count_kind(ProviderKind::Indexer)),
        ("Applications", count_kind(ProviderKind::Application)),
        ("IndexerProxies", count_kind(ProviderKind::IndexerProxy)),
        ("DownloadClients", count_kind(ProviderKind::DownloadClient)),
        ("Notifications", count_kind(ProviderKind::Notification)),
        ("IndexerStatus", indexer_statuses.len()),
        ("ApplicationStatus", count_status(ProviderKind::Application)),
        ("DownloadClientStatus", count_status(ProviderKind::DownloadClient)),
        ("NotificationStatus", count_status(ProviderKind::Notification)),
        ("AppSyncProfiles", app_sync_profiles.len()),
        ("ApplicationIndexerMapping", mappings.len()),
        ("IndexerDefinitionVersions", definition_versions.len()),
        ("History", history.len()),
    ]);
    let source = legacy_db.display().to_string();
    let sequences: Vec<(String, i64)> = {
        let mut stmt = legacy.prepare("SELECT name, seq FROM sqlite_sequence")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        rows.collect::<Result<_, _>>()?
    };

    db.call_blocking(move |conn| {
        let held: i64 = conn.query_row(
            "SELECT (SELECT COUNT(*) FROM providers) + (SELECT COUNT(*) FROM history)",
            [],
            |r| r.get(0),
        )?;
        anyhow::ensure!(
            held == 0,
            "target database already holds data; import into an empty database"
        );
        let tx = conn.transaction()?;
        shared.write(&tx)?;
        // A blank start seeds the "Standard" profile; the original's rows
        // take its place.
        tx.execute("DELETE FROM app_sync_profiles", [])?;
        for p in &app_sync_profiles {
            write_row(&tx, format_args!("AppSyncProfiles {}", p.id), |tx| {
                store::prowlarr::insert_app_sync_profile(tx, p)
            })?;
        }
        for p in &providers {
            write_row(&tx, format_args!("{} {} ({})", p.kind, p.id, p.name), |tx| {
                store::providers::insert_provider(tx, p)
            })?;
        }
        for (id, status, cookies, expiration) in &indexer_statuses {
            store::provider_status::upsert_provider_status(&tx, ProviderKind::Indexer, *id, status)?;
            let expiration = expiration.as_deref().and_then(time::parse_utc_precise);
            store::prowlarr::set_indexer_cookies(&tx, *id, cookies.as_deref(), expiration)?;
        }
        for (kind, id, status) in &statuses {
            store::provider_status::upsert_provider_status(&tx, *kind, *id, status)?;
        }
        for m in &mappings {
            write_row(&tx, format_args!("ApplicationIndexerMapping {}", m.id), |tx| {
                store::prowlarr::insert_indexer_mapping(tx, m)
            })?;
        }
        for v in &definition_versions {
            write_row(&tx, format_args!("IndexerDefinitionVersions {}", v.id), |tx| {
                store::prowlarr::insert_definition_version(tx, v)
            })?;
        }
        for h in &history {
            write_row(&tx, format_args!("History {}", h.id), |tx| {
                store::prowlarr::insert_history(tx, h)
            })?;
        }
        // The originals never reuse an id once its row is deleted; the
        // counters continue where theirs stopped.
        for (table, seq) in &sequences {
            let kind = match table.as_str() {
                "Indexers" => Some(ProviderKind::Indexer),
                "Applications" => Some(ProviderKind::Application),
                "IndexerProxies" => Some(ProviderKind::IndexerProxy),
                "DownloadClients" => Some(ProviderKind::DownloadClient),
                "Notifications" => Some(ProviderKind::Notification),
                _ => None,
            };
            if let Some(kind) = kind {
                store::providers::set_provider_sequence(&tx, kind, *seq)?;
                continue;
            }
            let ours = match table.as_str() {
                "History" => "history",
                "Commands" => "commands",
                "Tags" => "tags",
                "CustomFilters" => "custom_filters",
                "AppSyncProfiles" => "app_sync_profiles",
                "ApplicationIndexerMapping" => "application_indexer_mapping",
                _ => continue,
            };
            store::sequence::seed(&tx, ours, *seq)?;
        }
        store::config::set_meta(&tx, "source.app", "Prowlarr")?;
        store::config::set_meta(&tx, "source.path", &source)?;
        store::config::set_meta(&tx, "source.migration", &migration_version.to_string())?;
        store::config::set_meta(&tx, "imported_at", &time::format_utc(Utc::now()))?;
        tx.commit()?;
        Ok(())
    })?;

    for (table, n) in &report.counts {
        tracing::info!(table, rows = n, "imported");
    }
    for note in &report.notes {
        tracing::warn!("{note}");
    }
    Ok(report)
}

/// The definitions of a data directory imported in place: `Definitions/`
/// and `Definitions/Custom/`, the YAML files at their top level, copied to
/// the same places under `target` (Unarr's data directory of the
/// personality). A backup holds none; a folder already there is left as it
/// is. Returns how many files were copied.
pub fn copy_definitions(source_dir: &Path, target: &Path) -> anyhow::Result<usize> {
    let mut copied = 0;
    for sub in ["Definitions", "Definitions/Custom"] {
        let from = source_dir.join(sub);
        if !from.is_dir() {
            continue;
        }
        let to = target.join(sub);
        std::fs::create_dir_all(&to).with_context(|| format!("creating {}", to.display()))?;
        for entry in std::fs::read_dir(&from).with_context(|| format!("reading {}", from.display()))? {
            let path = entry?.path();
            let is_yaml = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("yml"));
            if !path.is_file() || !is_yaml {
                continue;
            }
            let dest = to.join(path.file_name().unwrap_or_default());
            if dest.exists() {
                continue;
            }
            std::fs::copy(&path, &dest).with_context(|| format!("copying {}", path.display()))?;
            copied += 1;
        }
    }
    if copied > 0 {
        tracing::info!(files = copied, "imported the definitions of the data directory");
    }
    Ok(copied)
}

#[cfg(test)]
mod tests {
    use super::*;
    use unarr_core::Personality;

    fn fixture() -> std::path::PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/prowlarr/prowlarr.db")
    }

    /// The importer reads a database of the pinned Prowlarr
    /// (`upstream/prowlarr.pin`): a new pin with a higher migration level
    /// fails here until the mapping is checked against it (issue #9).
    #[test]
    fn the_pinned_release_is_within_the_known_migrations() {
        let pinned = unarr_core::pin::PROWLARR.migration;
        assert!(
            (MIN_MIGRATION..=MAX_KNOWN_MIGRATION).contains(&pinned),
            "Prowlarr pinned at migration {pinned}, the importer knows {MIN_MIGRATION}..={MAX_KNOWN_MIGRATION}"
        );
    }

    #[test]
    fn imports_every_table_of_the_fixture() {
        let db = Db::open_in_memory_for(Personality::Prowlarr).unwrap();
        let report = import(&fixture(), &db).unwrap();
        assert_eq!(report.migration_version, 44);
        // Every table of the map is read; `Commands`, the queue's past, is
        // not imported (as for the others) and the anonymiser emptied it.
        assert!(report.skipped.is_empty(), "{:?}", report.skipped);
        for (table, rows) in [
            ("Indexers", 20),
            ("IndexerStatus", 20),
            ("IndexerProxies", 1),
            ("Applications", 3),
            ("ApplicationStatus", 3),
            ("ApplicationIndexerMapping", 55),
            ("AppSyncProfiles", 2),
            ("DownloadClients", 2),
            ("DownloadClientStatus", 1),
            ("Notifications", 1),
            ("Tags", 5),
            ("CustomFilters", 2),
            ("Config", 9),
            ("ScheduledTasks", 9),
            ("Users", 1),
            ("IndexerDefinitionVersions", 0),
            ("History", 21_185),
        ] {
            assert_eq!(report.counts.get(table).copied(), Some(rows), "{table}");
        }
        let (indexer, history) = db
            .call_blocking(|c| {
                let indexer = store::providers::get_provider(c, ProviderKind::Indexer, 1)?.unwrap();
                let history = store::prowlarr::history_page(c, &Default::default(), true, 0, 1)?;
                Ok((indexer, history))
            })
            .unwrap();
        assert_eq!(indexer.name, "NZBgeek");
        assert_eq!(indexer.attributes["added"], "2026-02-28T16:17:34Z");
        assert_eq!(indexer.attributes["appProfileId"], 1);
        assert_eq!(history.1, 21_185);
        assert!(history.0[0].date.starts_with("2026-12-01T19:22:25."));
        // A second import into the same database is refused.
        assert!(import(&fixture(), &db).is_err());
    }

    #[test]
    fn copies_the_definitions_of_a_data_directory() {
        let dir = std::env::temp_dir().join(format!("unarr-prowlarr-defs-{}", std::process::id()));
        let (source, target) = (dir.join("source"), dir.join("target"));
        std::fs::create_dir_all(source.join("Definitions/Custom")).unwrap();
        std::fs::write(source.join("Definitions/a.yml"), "id: a\n").unwrap();
        std::fs::write(source.join("Definitions/readme.txt"), "x").unwrap();
        std::fs::write(source.join("Definitions/Custom/b.yml"), "id: b\n").unwrap();
        assert_eq!(copy_definitions(&source, &target).unwrap(), 2);
        assert!(target.join("Definitions/a.yml").is_file());
        assert!(target.join("Definitions/Custom/b.yml").is_file());
        assert!(!target.join("Definitions/readme.txt").exists());
        assert_eq!(copy_definitions(&source, &target).unwrap(), 0);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
