//! Reading an original application's SQLite database: what the importers
//! of every personality share.
//!
//! The legacy schema is read table by table through `SELECT *` and columns are
//! fetched by name, so a column added by a later migration is simply absent
//! (and defaulted) on older databases.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::Context;
use chrono::{DateTime, NaiveDate, Utc};
use rusqlite::types::{FromSql, Value as SqlValue};
use rusqlite::{Connection, OpenFlags, Row, Statement};
use serde::de::DeserializeOwned;
use serde_json::Value;
use unarr_core::indexers::rss::ReleaseInfo;
use unarr_core::model::*;
use unarr_core::store::provider_status::ProviderStatus;
use unarr_core::time;

/// What an import did.
#[derive(Debug, Default)]
pub struct ImportReport {
    pub migration_version: i64,
    /// Rows imported per legacy table.
    pub counts: BTreeMap<&'static str, usize>,
    /// Human-readable notes about anything skipped or defaulted.
    pub notes: Vec<String>,
    /// Legacy tables with rows the importer does not carry over, with
    /// their row counts.
    pub skipped: BTreeMap<String, i64>,
}

/// Tables with rows that nothing reads, by name: those not in `handled`.
pub(crate) fn skipped_tables(legacy: &Connection, handled: &[&str]) -> anyhow::Result<BTreeMap<String, i64>> {
    let mut stmt = legacy.prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")?;
    let names: Vec<String> = stmt
        .query_map([], |r| r.get::<_, String>(0))?
        .collect::<Result<_, _>>()?;
    let mut out = BTreeMap::new();
    for name in names {
        if handled.contains(&name.as_str()) {
            continue;
        }
        let rows: i64 = legacy.query_row(&format!("SELECT count(*) FROM \"{name}\""), [], |r| r.get(0))?;
        if rows > 0 {
            out.insert(name, rows);
        }
    }
    Ok(out)
}

/// A release as the originals store it (`ReleaseInfo` serialised by their
/// JSON settings: `downloadProtocol`, languages as objects), mapped to
/// Unarr's.
pub(crate) fn legacy_release(v: &Value) -> ReleaseInfo {
    let text = |k: &str| v[k].as_str().map(String::from);
    let int = |k: &str| v[k].as_i64().unwrap_or(0);
    ReleaseInfo {
        guid: text("guid").unwrap_or_default(),
        title: text("title").unwrap_or_default(),
        size: int("size"),
        download_url: text("downloadUrl"),
        info_url: text("infoUrl"),
        comment_url: text("commentUrl"),
        indexer_id: int("indexerId"),
        indexer: text("indexer").unwrap_or_default(),
        indexer_priority: v["indexerPriority"].as_i64().unwrap_or(25),
        season_search_maximum_single_episode_age: int("seasonSearchMaximumSingleEpisodeAge"),
        protocol: match v["downloadProtocol"]
            .as_str()
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("usenet") => Protocol::Usenet,
            Some("torrent") => Protocol::Torrent,
            _ => protocol(int("downloadProtocol")),
        },
        tvdb_id: int("tvdbId"),
        tv_rage_id: int("tvRageId"),
        // Sonarr stores the id as text, Radarr its number.
        imdb_id: text("imdbId").or_else(|| {
            Some(int("imdbId"))
                .filter(|n| *n > 0)
                .map(|n| format!("tt{n:07}"))
        }),
        tmdb_id: int("tmdbId"),
        publish_date: text("publishDate")
            .and_then(|s| time::parse_utc(&s))
            .unwrap_or(DateTime::<Utc>::UNIX_EPOCH),
        languages: v["languages"]
            .as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|l| l["id"].as_i64().or_else(|| l.as_i64()))
                    .collect()
            })
            .unwrap_or_default(),
        indexer_flags: int("indexerFlags"),
        magnet_url: text("magnetUrl"),
        info_hash: text("infoHash"),
        seeders: v["seeders"].as_i64(),
        peers: v["peers"].as_i64(),
        container: text("container"),
        pending_release_reason: None,
    }
}

/// The status rows of a provider kind.
pub(crate) fn read_statuses(
    legacy: &Connection,
    table: &'static str,
) -> anyhow::Result<Vec<(i64, ProviderStatus)>> {
    read_table(legacy, table, |r| {
        Ok((
            r.req("ProviderId")?,
            ProviderStatus {
                initial_failure: r.timestamp("InitialFailure")?,
                most_recent_failure: r.timestamp("MostRecentFailure")?,
                escalation_level: r.or("EscalationLevel", 0)?,
                disabled_till: r.timestamp("DisabledTill")?,
                last_rss_sync_release_info: r
                    .json_opt("LastRssSyncReleaseInfo")?
                    .map(|v| serde_json::to_string(&legacy_release(&v)).unwrap_or_default()),
            },
        ))
    })
}

/// Open the legacy database read-only, and only read-only: the original's
/// data is never changed, as the README promises. (In a writable folder,
/// SQLite may leave a `-shm` and an empty `-wal` next to a WAL database.)
///
/// When the folder is writable, SQLite replays a leftover `-wal` itself,
/// creating the `-shm` it needs; a leftover rollback journal cannot be
/// applied without writing, so that import stops with a message.
///
/// When the folder is not writable (a read-only mount, say), SQLite cannot
/// create the `-shm` of a database in WAL mode, which the originals use, and
/// even a read-only open fails. The database is then opened `immutable`: the
/// originals are stopped before an import, so nothing changes it meanwhile.
/// An immutable open ignores a `-wal` or a journal, so a non-empty one left
/// behind stops the import instead of being silently skipped.
pub(crate) fn open_legacy(path: &Path) -> anyhow::Result<Connection> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    open_legacy_in(path, is_writable(folder))
}

/// Whether the current user may create files in `dir`: `access(2)` with
/// `W_OK`, which also fails on a read-only file system.
fn is_writable(dir: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(dir.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `c` is a valid NUL-terminated string for the whole call.
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// [`open_legacy`] with the writability of the folder given.
fn open_legacy_in(path: &Path, writable: bool) -> anyhow::Result<Connection> {
    let ro = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let conn = if writable {
        Connection::open_with_flags(path, ro)
            .with_context(|| format!("opening {} read-only", path.display()))?
    } else {
        for (suffix, holds) in [
            ("-wal", "changes not yet in the database"),
            ("-journal", "a write that did not finish"),
        ] {
            let mut side = path.as_os_str().to_owned();
            side.push(suffix);
            let side = Path::new(&side);
            if std::fs::metadata(side).is_ok_and(|m| m.len() > 0) {
                anyhow::bail!(
                    "{} is left next to {} in a folder Unarr cannot write to: it holds {holds}, \
                     which a read-only folder does not let SQLite resolve. \
                     Start the original application and stop it cleanly (it then removes the file), \
                     or import a copy of the folder from a writable place",
                    side.display(),
                    path.display()
                );
            }
        }
        tracing::info!(path = %path.display(), "the folder is read-only: opening the database immutable");
        Connection::open_with_flags(immutable_uri(path)?, ro | OpenFlags::SQLITE_OPEN_URI)
            .with_context(|| format!("opening {} read-only (immutable)", path.display()))?
    };
    // Force a read so journal recovery problems surface here.
    conn.query_row("SELECT count(*) FROM VersionInfo", [], |r| r.get::<_, i64>(0))
        .with_context(|| {
            format!(
                "reading {} read-only; if the original application left a journal behind, \
                 stop it or copy its files (the database with any -wal and -shm) and import the copy",
                path.display()
            )
        })?;
    Ok(conn)
}

/// The URI under which another connection (an `ATTACH`) reads the legacy
/// database as [`open_legacy`] does: read-only, and immutable when its
/// folder cannot be written to. Call it after [`open_legacy`], which
/// refuses the leftover `-wal` or journal an immutable read would skip.
pub(crate) fn read_only_uri(path: &Path) -> anyhow::Result<String> {
    let folder = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    read_only_uri_in(path, is_writable(folder))
}

/// [`read_only_uri`] with the writability of the folder given.
fn read_only_uri_in(path: &Path, writable: bool) -> anyhow::Result<String> {
    if writable {
        Ok(file_uri(path)? + "?mode=ro")
    } else {
        Ok(file_uri(path)? + "?mode=ro&immutable=1")
    }
}

/// `file://<absolute path>?immutable=1`.
fn immutable_uri(path: &Path) -> anyhow::Result<String> {
    Ok(file_uri(path)? + "?immutable=1")
}

/// `file://<absolute path>`, with the characters a URI path cannot hold as
/// such percent-encoded. The authority is spelled out (empty) so that a
/// path starting with `//` is not read as one.
fn file_uri(path: &Path) -> anyhow::Result<String> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::path::absolute(path).with_context(|| format!("resolving {}", path.display()))?;
    let mut uri = String::from("file://");
    for &b in path.as_os_str().as_bytes() {
        if b.is_ascii_alphanumeric() || b"/-._~".contains(&b) {
            uri.push(b as char);
        } else {
            uri.push_str(&format!("%{b:02X}"));
        }
    }
    Ok(uri)
}

/// Row with column lookup by name that tolerates absent columns.
#[derive(Clone, Copy)]
pub(crate) struct LegacyRow<'a> {
    row: &'a Row<'a>,
    names: &'a [String],
    table: &'static str,
    /// An optional cell that cannot be read counts as empty, instead of
    /// leaving out the row ([`read_library`]).
    lenient: bool,
}

impl LegacyRow<'_> {
    fn index(&self, name: &str) -> Option<usize> {
        self.names.iter().position(|n| n == name)
    }

    /// The row with every cell needed: where an empty value would mean
    /// something else than "not known".
    pub(crate) fn strict(&self) -> Self {
        LegacyRow {
            lenient: false,
            ..*self
        }
    }

    /// What an optional cell that cannot be read counts as.
    fn unreadable<T: Default>(&self, name: &str, e: anyhow::Error) -> anyhow::Result<T> {
        if !self.lenient {
            return Err(e);
        }
        tracing::warn!("{} {}: {name} taken as empty: {e:#}", self.table, self.id());
        Ok(T::default())
    }

    /// The row's id, for the log.
    fn id(&self) -> String {
        match self.index("Id").map(|i| self.row.get::<_, SqlValue>(i)) {
            Some(Ok(SqlValue::Integer(id))) => id.to_string(),
            _ => "without an id".into(),
        }
    }

    fn needed(&self, name: &str) -> anyhow::Result<usize> {
        self.index(name)
            .ok_or_else(|| rusqlite::Error::InvalidColumnName(name.to_string()))
            .with_context(|| format!("{}.{name} is missing in this database", self.table))
    }

    /// Required column.
    pub(crate) fn req<T: FromSql>(&self, name: &str) -> anyhow::Result<T> {
        let i = self.needed(name)?;
        self.row
            .get::<_, T>(i)
            .with_context(|| format!("{}.{name}", self.table))
    }

    /// Column that may be NULL or absent.
    pub(crate) fn opt<T: FromSql>(&self, name: &str) -> anyhow::Result<Option<T>> {
        match self.index(name) {
            None => Ok(None),
            Some(i) => self
                .row
                .get::<_, Option<T>>(i)
                .with_context(|| format!("{}.{name}", self.table))
                .or_else(|e| self.unreadable(name, e)),
        }
    }

    /// Column with a default when NULL or absent.
    pub(crate) fn or<T: FromSql>(&self, name: &str, default: T) -> anyhow::Result<T> {
        Ok(self.opt(name)?.unwrap_or(default))
    }

    pub(crate) fn text(&self, name: &str) -> anyhow::Result<Option<String>> {
        // Sonarr stores the empty string for "no value" in several text
        // columns; the API omits those, so they become None here.
        Ok(self.opt::<String>(name)?.filter(|s| !s.is_empty()))
    }

    pub(crate) fn flag(&self, name: &str, default: bool) -> anyhow::Result<bool> {
        Ok(self.or::<i64>(name, default as i64)? != 0)
    }

    pub(crate) fn json<T: DeserializeOwned + Default>(&self, name: &str) -> anyhow::Result<T> {
        match self.opt::<String>(name)? {
            Some(s) if !s.trim().is_empty() => serde_json::from_str(&s)
                .with_context(|| format!("{}.{name} JSON", self.table))
                .or_else(|e| self.unreadable(name, e)),
            _ => Ok(T::default()),
        }
    }

    pub(crate) fn json_opt(&self, name: &str) -> anyhow::Result<Option<Value>> {
        match self.opt::<String>(name)? {
            Some(s) if !s.trim().is_empty() => serde_json::from_str(&s)
                .map(Some)
                .with_context(|| format!("{}.{name} JSON", self.table))
                .or_else(|e| self.unreadable(name, e)),
            _ => Ok(None),
        }
    }

    pub(crate) fn timestamp(&self, name: &str) -> anyhow::Result<Option<DateTime<Utc>>> {
        match self.opt::<SqlValue>(name)? {
            None | Some(SqlValue::Null) => Ok(None),
            Some(SqlValue::Text(s)) => time::parse_utc(&s)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("{}.{name}: bad timestamp {s:?}", self.table))
                .or_else(|e| self.unreadable(name, e)),
            Some(other) => self.unreadable(
                name,
                anyhow::anyhow!("{}.{name}: unexpected {other:?}", self.table),
            ),
        }
    }

    /// A date the originals hold as a `DateTime`: a NULL reads as the first
    /// day of the year 1 there.
    pub(crate) fn timestamp_req(&self, name: &str) -> anyhow::Result<DateTime<Utc>> {
        self.needed(name)?;
        Ok(self.timestamp(name)?.unwrap_or_else(|| {
            NaiveDate::from_ymd_opt(1, 1, 1)
                .expect("a constant date")
                .and_time(chrono::NaiveTime::MIN)
                .and_utc()
        }))
    }

    pub(crate) fn date(&self, name: &str) -> anyhow::Result<Option<NaiveDate>> {
        match self.text(name)? {
            None => Ok(None),
            Some(s) => time::parse_date(&s)
                .map(Some)
                .ok_or_else(|| anyhow::anyhow!("{}.{name}: bad date {s:?}", self.table))
                .or_else(|e| self.unreadable(name, e)),
        }
    }
}

/// Run `SELECT * FROM table` and map every row. A row that cannot be read
/// is left out with a warning: the originals start on such a database, and
/// so does Unarr. A column that is missing stops the import, and so does a
/// library in which nothing can be read.
pub(crate) fn read_table<T>(
    legacy: &Connection,
    table: &'static str,
    map: impl FnMut(&LegacyRow) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    read_rows(legacy, table, false, map)
}

/// [`read_table`] for the library and its history, where a row is worth more
/// than a cell of it: an optional cell that cannot be read is taken as empty.
/// Not for a setting, which could then apply to more than it was made for.
pub(crate) fn read_library<T>(
    legacy: &Connection,
    table: &'static str,
    map: impl FnMut(&LegacyRow) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    read_rows(legacy, table, true, map)
}

fn read_rows<T>(
    legacy: &Connection,
    table: &'static str,
    lenient: bool,
    mut map: impl FnMut(&LegacyRow) -> anyhow::Result<T>,
) -> anyhow::Result<Vec<T>> {
    let exists: i64 = legacy.query_row(
        "SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = ?1",
        [table],
        |r| r.get(0),
    )?;
    if exists == 0 {
        tracing::warn!(table, "legacy table missing, skipping");
        return Ok(Vec::new());
    }
    let mut stmt: Statement = legacy.prepare(&format!("SELECT * FROM \"{table}\" ORDER BY Id"))?;
    let names: Vec<String> = stmt.column_names().map(|s| s.to_string()).collect();
    let mut rows = stmt.query([])?;
    let mut out = Vec::new();
    let mut left_out = 0;
    while let Some(row) = rows.next()? {
        let row = LegacyRow {
            row,
            names: &names,
            table,
            lenient,
        };
        match map(&row) {
            Ok(read) => out.push(read),
            Err(e) if is_missing_column(&e) => return Err(e),
            Err(e) => {
                left_out += 1;
                tracing::warn!("{table} {}: row left out of the import: {e:#}", row.id());
            }
        }
    }
    // Not a bad row or two, and an empty library would never be read again.
    anyhow::ensure!(
        !(out.is_empty() && left_out > 1 && ["Series", "Movies", "MovieMetadata"].contains(&table)),
        "none of the {left_out} rows of {table} can be read"
    );
    Ok(out)
}

/// Write one row. The originals have fewer constraints than Unarr, so a row
/// may be there twice or belong to something that is gone: it is left out
/// with a warning. Any other error (a full disk) still stops the import.
pub(crate) fn write_row(
    tx: &Connection,
    what: impl std::fmt::Display,
    insert: impl FnOnce(&Connection) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    tx.execute_batch("SAVEPOINT import_row")?;
    let written = insert(tx);
    match written {
        Err(e) if is_constraint(&e) => {
            tx.execute_batch("ROLLBACK TO import_row; RELEASE import_row")?;
            tracing::warn!("{what}: row left out of the import: {e:#}");
            Ok(())
        }
        Err(e) => Err(e.context(what.to_string())),
        Ok(()) => Ok(tx.execute_batch("RELEASE import_row")?),
    }
}

/// A database of a version not known yet, not a bad row.
fn is_missing_column(e: &anyhow::Error) -> bool {
    matches!(e.downcast_ref(), Some(rusqlite::Error::InvalidColumnName(_)))
}

fn is_constraint(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code)
            == Some(rusqlite::ErrorCode::ConstraintViolation)
    })
}

/// `{"quality": 7, "revision": {"version": 1, "real": 0, "isRepack": false}}`
pub(crate) fn quality_model(v: Option<Value>) -> QualityModel {
    let Some(v) = v else {
        return QualityModel::default();
    };
    QualityModel {
        quality_id: v["quality"].as_i64().unwrap_or(0),
        version: v["revision"]["version"].as_i64().unwrap_or(1),
        real: v["revision"]["real"].as_i64().unwrap_or(0),
        is_repack: v["revision"]["isRepack"].as_bool().unwrap_or(false),
    }
}

pub(crate) fn protocol(v: i64) -> Protocol {
    match v {
        1 => Protocol::Usenet,
        2 => Protocol::Torrent,
        _ => Protocol::Unknown,
    }
}

pub(crate) fn history_event(v: i64) -> HistoryEvent {
    HistoryEvent::from_number(v).unwrap_or(HistoryEvent::Unknown)
}

/// A provider row (indexer, download client, notification, import list,
/// metadata consumer): the columns every kind has, with the flags of its
/// kind as `attributes`.
pub(crate) fn provider_row(r: &LegacyRow, kind: ProviderKind, attributes: Value) -> anyhow::Result<Provider> {
    Ok(Provider {
        kind,
        id: r.req("Id")?,
        name: r.req("Name")?,
        implementation: r.req("Implementation")?,
        config_contract: r.or("ConfigContract", String::new())?,
        settings: r.json_opt("Settings")?.unwrap_or(serde_json::json!({})),
        tags: r.json("Tags")?,
        attributes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use unarr_core::Db;
    use unarr_core::Personality;

    type Import = fn(&Path, &Db) -> anyhow::Result<ImportReport>;

    const FIXTURES: [(&str, Personality, Import); 4] = [
        ("sonarr/sonarr.db", Personality::Sonarr, crate::sonarr::import),
        ("radarr/radarr.db", Personality::Radarr, crate::radarr::import),
        (
            "prowlarr/prowlarr.db",
            Personality::Prowlarr,
            crate::prowlarr::import,
        ),
        ("lidarr/lidarr.db", Personality::Lidarr, crate::lidarr::import),
    ];

    fn fixture(rel: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../tests/fixtures")
            .join(rel)
    }

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("unarr-ro-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A copy of a fixture in WAL mode, as the originals keep their
    /// databases, cleanly closed: no `-wal` or `-shm` next to it.
    fn wal_copy(rel: &str, dir: &Path) -> PathBuf {
        let copy = dir.join(Path::new(rel).file_name().unwrap());
        std::fs::copy(fixture(rel), &copy).unwrap();
        let conn = Connection::open(&copy).unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode, "wal");
        drop(conn);
        assert_eq!(
            std::fs::read(&copy).unwrap()[18..20],
            [2, 2],
            "WAL mode in the header"
        );
        copy
    }

    fn side(path: &Path, suffix: &str) -> PathBuf {
        let mut s = path.as_os_str().to_owned();
        s.push(suffix);
        PathBuf::from(s)
    }

    /// The path every importer opens through: a WAL database in a folder
    /// that cannot be written to is read immutable, and nothing is created
    /// next to it.
    #[test]
    fn a_wal_database_in_a_read_only_folder_is_read_immutable() {
        for (rel, _, _) in FIXTURES {
            let dir = temp_dir("immutable");
            let copy = wal_copy(rel, &dir);
            let conn = open_legacy_in(&copy, false).unwrap();
            let n: i64 = conn
                .query_row("SELECT count(*) FROM VersionInfo", [], |r| r.get(0))
                .unwrap();
            assert!(n > 0, "{rel}");
            drop(conn);
            assert!(!side(&copy, "-shm").exists(), "{rel}: -shm created");
            assert!(!side(&copy, "-wal").exists(), "{rel}: -wal created");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// The characters a URI would read otherwise are percent-encoded.
    #[test]
    fn the_immutable_uri_encodes_the_path() {
        let uri = immutable_uri(Path::new("/data/a b?#%/sonarr.db")).unwrap();
        assert_eq!(uri, "file:///data/a%20b%3F%23%25/sonarr.db?immutable=1");
        // A path given with two leading slashes is not read as an authority.
        let uri = immutable_uri(Path::new("//data/sonarr.db")).unwrap();
        assert_eq!(uri, "file:////data/sonarr.db?immutable=1");
        let dir = temp_dir("a b?#%");
        let copy = wal_copy("sonarr/sonarr.db", &dir);
        open_legacy_in(&copy, false).unwrap();
        let mut doubled = std::ffi::OsString::from("/");
        doubled.push(&copy);
        open_legacy_in(Path::new(&doubled), false).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The URI of an `ATTACH` (Lidarr's music tables) reads a WAL database
    /// in a read-only folder immutable too, and creates nothing next to it.
    #[test]
    fn an_attached_wal_database_in_a_read_only_folder_is_read_immutable() {
        let dir = temp_dir("attach a?#%");
        let copy = wal_copy("lidarr/lidarr.db", &dir);
        let uri = read_only_uri_in(&copy, false).unwrap();
        assert!(
            uri.starts_with("file:///") && uri.ends_with("?mode=ro&immutable=1"),
            "{uri}"
        );
        let conn = Connection::open_in_memory().unwrap();
        conn.execute("ATTACH DATABASE ?1 AS legacy", [&uri]).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM legacy.Artists", [], |r| r.get(0))
            .unwrap();
        assert!(n > 0);
        drop(conn);
        assert!(!side(&copy, "-shm").exists(), "-shm created");
        assert!(!side(&copy, "-wal").exists(), "-wal created");
        assert!(read_only_uri_in(&copy, true).unwrap().ends_with("?mode=ro"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A `-wal` left behind holds pages an immutable open would not read:
    /// the import stops and says what to do.
    #[test]
    fn a_leftover_wal_in_a_read_only_folder_is_refused() {
        let dir = temp_dir("leftover");
        let live = dir.join("live");
        std::fs::create_dir_all(&live).unwrap();
        let db = wal_copy("sonarr/sonarr.db", &live);
        let conn = Connection::open(&db).unwrap();
        conn.execute_batch("PRAGMA wal_autocheckpoint = 0; DELETE FROM Series;")
            .unwrap();
        // The files as a crashed or still running original leaves them.
        let left = dir.join("left");
        std::fs::create_dir_all(&left).unwrap();
        for suffix in ["", "-wal"] {
            std::fs::copy(side(&db, suffix), side(&left.join("sonarr.db"), suffix)).unwrap();
        }
        drop(conn);
        let err = open_legacy_in(&left.join("sonarr.db"), false).unwrap_err();
        let msg = format!("{err:#}");
        assert!(msg.contains("sonarr.db-wal"), "{msg}");
        assert!(msg.contains("stop it cleanly"), "{msg}");
        // A writable folder lets SQLite replay it: the deletion is seen.
        let conn = open_legacy_in(&left.join("sonarr.db"), true).unwrap();
        let n: i64 = conn
            .query_row("SELECT count(*) FROM Series", [], |r| r.get(0))
            .unwrap();
        assert_eq!(n, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The whole import, and Prowlarr's definitions, from a folder whose
    /// permissions forbid writing. Root writes anyway, so there the folder
    /// stays writable and only the importers' normal path runs.
    #[test]
    fn imports_from_a_read_only_folder() {
        for (rel, personality, import) in FIXTURES {
            let dir = temp_dir("folder");
            let copy = wal_copy(rel, &dir);
            let prowlarr = rel.starts_with("prowlarr");
            if prowlarr {
                std::fs::create_dir_all(dir.join("Definitions")).unwrap();
                std::fs::write(dir.join("Definitions/a.yml"), "id: a\n").unwrap();
            }
            set_mode(&dir, 0o555);
            let report = import(&copy, &Db::open_in_memory_for(personality).unwrap());
            let target = temp_dir("target");
            let copied = prowlarr.then(|| crate::prowlarr::copy_definitions(&dir, &target));
            set_mode(&dir, 0o755);
            assert!(report.unwrap().migration_version > 0, "{rel}");
            if let Some(copied) = copied {
                assert_eq!(copied.unwrap(), 1);
                assert!(target.join("Definitions/a.yml").is_file());
            }
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_dir_all(&target);
        }
    }

    fn set_mode(dir: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(mode)).unwrap();
    }

    /// Rows the originals start on, whatever their pages answer: none stops
    /// the import, and the library's keep what can be read of them.
    #[test]
    fn a_bad_row_never_stops_the_import() {
        let odd: [&[&str]; 4] = [
            &[
                "UPDATE Series SET Added = NULL, Tags = '[1, 1]', Actors = 'no json' WHERE Id = 1",
                "UPDATE Series SET Seasons = '[{\"seasonNumber\":1,\"monitored\":true},{\"seasonNumber\":1,\"monitored\":false}]' WHERE Id = 22",
                "UPDATE Episodes SET AirDate = 'soon' WHERE SeriesId = 1",
                "UPDATE EpisodeFiles SET DateAdded = 'then', MediaInfo = '{' WHERE Id = 361",
                "UPDATE EpisodeFiles SET Quality = '{' WHERE Id = (SELECT min(Id) FROM EpisodeFiles)",
                "INSERT INTO PendingReleases (SeriesId, Title, Added, ParsedEpisodeInfo, Release, Reason) VALUES (1, 'x', '2026-03-06 07:48:20Z', '{}', 'no json', 1)",
                "UPDATE DownloadHistory SET EventType = 99 WHERE Id = (SELECT min(Id) FROM DownloadHistory)",
                "UPDATE History SET Data = '{', Date = 'x' WHERE Id = (SELECT min(Id) FROM History)",
                "UPDATE Blocklist SET Date = 'x' WHERE Id = (SELECT min(Id) FROM Blocklist)",
            ],
            &[
                "UPDATE Movies SET Tags = '[', Added = 'x' WHERE Id = (SELECT min(Id) FROM Movies)",
                "UPDATE MovieMetadata SET Images = '[', InCinemas = 'x' WHERE Id = (SELECT min(Id) FROM MovieMetadata)",
                "UPDATE MovieFiles SET MediaInfo = '{' WHERE Id = (SELECT min(Id) FROM MovieFiles)",
                "INSERT INTO PendingReleases (MovieId, Title, Added, ParsedMovieInfo, Release, Reason) VALUES (1, 'x', '2026-03-06 07:48:20Z', '{}', 'no json', 1)",
            ],
            &["UPDATE History SET Date = 'x', Data = '{' WHERE Id = (SELECT min(Id) FROM History)"],
            &[
                "UPDATE Artists SET Added = NULL, Tags = '[1, 1]' WHERE Id = (SELECT min(Id) FROM Artists)",
                "UPDATE QualityProfiles SET Items = '[' WHERE Id = (SELECT max(Id) FROM QualityProfiles)",
            ],
        ];
        // What every original has: a row of each that no longer reads.
        let shared = [
            "INSERT INTO CustomFilters (Type, Label, Filters) VALUES ('x', 'x', '[')",
            "UPDATE ScheduledTasks SET LastExecution = 'x' WHERE Id = (SELECT min(Id) FROM ScheduledTasks)",
            "UPDATE Indexers SET Settings = '{' WHERE Id = (SELECT min(Id) FROM Indexers)",
        ];
        let mut imported = Vec::new();
        for ((rel, personality, import), odd) in FIXTURES.into_iter().zip(odd) {
            let dir = temp_dir("bad-row");
            let copy = wal_copy(rel, &dir);
            let conn = Connection::open(&copy).unwrap();
            for sql in odd.iter().chain(&shared) {
                assert!(conn.execute(sql, []).unwrap() > 0, "{rel}: {sql}");
            }
            drop(conn);
            let db = Db::open_in_memory_for(personality).unwrap();
            let report = import(&copy, &db).unwrap_or_else(|e| panic!("{rel}: {e:#}"));
            imported.push((report, db));
            let _ = std::fs::remove_dir_all(&dir);
        }
        let (report, db) = &imported[0];
        assert_eq!(report.counts["Series"], 38);
        assert_eq!(report.counts["Episodes"], 1012);
        assert_eq!(
            report.counts["EpisodeFiles"], 345,
            "without the unreadable quality"
        );
        assert_eq!(report.counts["PendingReleases"], 0);
        assert_eq!(report.counts["History"], 1998);
        assert_eq!(report.counts["Blocklist"], 219);
        assert_eq!(imported[1].0.counts["PendingReleases"], 0);
        db.call_blocking(|conn| {
            let pitt = unarr_core::store::series::get(conn, 1)?.unwrap();
            assert_eq!(time::format_utc(pitt.added), "0001-01-01T00:00:00Z");
            assert_eq!((pitt.tags, pitt.quality_profile_id), (vec![1], 10));
            let seasons = unarr_core::store::series::get(conn, 22)?.unwrap().seasons;
            assert_eq!(seasons.len(), 1);
            assert!(seasons[0].monitored);
            Ok(())
        })
        .unwrap();
    }

    /// A renamed column is a version not known yet, not a bad row: the import
    /// stops and leaves nothing behind, so that a later one can succeed.
    #[test]
    fn a_missing_column_stops_the_import() {
        let renamed = [
            ("sonarr/sonarr.db", "Series", "Path", "series"),
            ("sonarr/sonarr.db", "Series", "Added", "series"),
            ("radarr/radarr.db", "Movies", "Path", "movies"),
            ("prowlarr/prowlarr.db", "Indexers", "Name", "providers"),
            ("lidarr/lidarr.db", "Artists", "Path", "artists"),
            ("lidarr/lidarr.db", "TrackFiles", "DateAdded", "artists"),
        ];
        for (rel, table, column, ours) in renamed {
            let (_, personality, import) = FIXTURES.into_iter().find(|f| f.0 == rel).unwrap();
            let dir = temp_dir("missing-column");
            let copy = wal_copy(rel, &dir);
            Connection::open(&copy)
                .unwrap()
                .execute_batch(&format!("ALTER TABLE {table} RENAME COLUMN {column} TO Renamed"))
                .unwrap();
            let db = Db::open_in_memory_for(personality).unwrap();
            let e = import(&copy, &db).expect_err(&format!("{table}.{column}"));
            assert!(format!("{e:#}").contains(column), "{e:#}");
            let rows: i64 = db
                .call_blocking(move |conn| {
                    Ok(conn.query_row(&format!("SELECT count(*) FROM {ours}"), [], |r| r.get(0))?)
                })
                .unwrap();
            assert_eq!(rows, 0, "{table}.{column}");
            let _ = std::fs::remove_dir_all(&dir);
        }
    }

    /// One bad row is left out even when it is the only one; a library in
    /// which nothing can be read stops the import.
    #[test]
    fn a_library_in_which_nothing_can_be_read_stops_the_import() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE Series (Id INTEGER, Path TEXT); INSERT INTO Series VALUES (1, NULL)",
        )
        .unwrap();
        let read = || read_library(&conn, "Series", |r| r.req::<String>("Path"));
        assert!(read().unwrap().is_empty());
        conn.execute("INSERT INTO Series VALUES (2, NULL)", []).unwrap();
        assert!(read().is_err());
        conn.execute("INSERT INTO Series VALUES (3, '/tv/A')", [])
            .unwrap();
        assert_eq!(read().unwrap(), ["/tv/A"]);
    }

    /// A row Unarr's constraints refuse is left out whole; the others stay.
    #[test]
    fn a_row_the_schema_refuses_is_left_out() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE a (id INTEGER PRIMARY KEY); CREATE TABLE b (id INTEGER PRIMARY KEY)",
        )
        .unwrap();
        for (a, b) in [(1, 1), (2, 1), (3, 3)] {
            write_row(&conn, format_args!("a {a}"), |tx| {
                tx.execute("INSERT INTO a VALUES (?1)", [a])?;
                tx.execute("INSERT INTO b VALUES (?1)", [b])?;
                Ok(())
            })
            .unwrap();
        }
        let ids: String = conn
            .query_row("SELECT group_concat(id) FROM a", [], |r| r.get(0))
            .unwrap();
        assert_eq!(ids, "1,3");
        assert!(write_row(&conn, "a 9", |_| anyhow::bail!("disk full")).is_err());
    }
}
