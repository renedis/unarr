//! The originals' validators of what a resource may hold, for the
//! resources of several applications: each rule is here once, with the
//! original's message. They are checked on save only: a value stored
//! before is still read.

use serde_json::{json, Value};
use unarr_core::model::{ProfileItem, ProviderKind};
use unarr_core::store;
use unarr_core::validation::{display_name, ValidationFailure};
use unarr_core::Personality;

use crate::error::{ApiError, ApiResult};
use crate::routes::settings_writes::{at_least, between, check, rule, upper_first};
use crate::schemas::{self, SchemaKind};
use crate::state::AppState;

// --- providers

/// The tags of a resource: a `HashSet<int>` in the originals, which keeps a
/// repeated one once and one that does not exist as it is.
pub(crate) fn tags_of(v: &Value) -> Vec<i64> {
    let mut out: Vec<i64> = Vec::new();
    for t in v.as_array().into_iter().flatten().filter_map(Value::as_i64) {
        if !out.contains(&t) {
            out.push(t);
        }
    }
    out
}

/// `InclusiveBetween(1, 50)` on the priority of an indexer or a download
/// client. Sonarr has no such rule. Prowlarr's FluentValidation names the
/// value too.
pub(crate) fn priority_failure(personality: Personality, body: &Value) -> Option<ValidationFailure> {
    if personality == Personality::Sonarr {
        return None;
    }
    let priority = body["priority"].as_i64().unwrap_or(0);
    let mut f = between("Priority", priority, 1, 50)?;
    if personality == Personality::Prowlarr {
        f.placeholders.push(("value".into(), json!(priority)));
    }
    Some(f)
}

/// `DownloadClientExistsValidator`: none, 0, or a client that is there.
pub(crate) async fn download_client_failure(
    state: &AppState,
    body: &Value,
) -> ApiResult<Option<ValidationFailure>> {
    let id = body["downloadClientId"].as_i64().unwrap_or(0);
    if id == 0 {
        return Ok(None);
    }
    let exists = state
        .db()
        .call(move |c| store::providers::get_provider(c, ProviderKind::DownloadClient, id))
        .await?
        .is_some();
    Ok((!exists).then(|| {
        rule(
            "DownloadClientId",
            "DownloadClientExistsValidator",
            "Download Client does not exist",
            json!(id),
        )
    }))
}

// --- quality definitions

/// `QualityDefinitionLimits.Max`, megabytes per minute. Lidarr's controller
/// validates nothing.
fn size_max(personality: Personality) -> Option<f64> {
    match personality {
        Personality::Sonarr => Some(1000.0),
        Personality::Radarr => Some(2000.0),
        Personality::Lidarr | Personality::Prowlarr => None,
    }
}

/// A size as FluentValidation prints it and as the JSON carries it: a
/// whole number without its fraction.
fn number(v: f64) -> Value {
    if v.fract() == 0.0 && v.abs() < i64::MAX as f64 {
        json!(v as i64)
    } else {
        json!(v)
    }
}

fn compared(property: &str, value: f64, bound: f64, at_least: bool) -> Option<ValidationFailure> {
    let failed = if at_least { value < bound } else { value > bound };
    failed.then(|| {
        let (code, words) = if at_least {
            ("GreaterThanOrEqualTo", "greater than or equal to")
        } else {
            ("LessThanOrEqualTo", "less than or equal to")
        };
        let mut f = rule(
            property,
            code,
            &format!(
                "'{}' must be {words} '{}'.",
                display_name(property),
                number(bound)
            ),
            number(value),
        );
        f.placeholders = vec![
            ("comparisonProperty".into(), json!("")),
            ("comparisonValue".into(), number(bound)),
        ];
        f
    })
}

/// `QualityDefinitionResourceValidator`: each size between its
/// neighbours, a size that is not sent between the limits.
fn quality_definition_failures(personality: Personality, body: &Value) -> Vec<ValidationFailure> {
    let Some(limit) = size_max(personality) else {
        return Vec::new();
    };
    let size = |key: &str| body.get(key).and_then(Value::as_f64);
    let (min, preferred, max) = (size("minSize"), size("preferredSize"), size("maxSize"));
    let mut failures = Vec::new();
    if let Some(v) = min {
        failures.extend(compared("MinSize", v, 0.0, true));
        failures.extend(compared("MinSize", v, preferred.unwrap_or(limit), false));
    }
    if let Some(v) = preferred {
        failures.extend(compared("PreferredSize", v, min.unwrap_or(0.0), true));
        failures.extend(compared("PreferredSize", v, max.unwrap_or(limit), false));
    }
    if let Some(v) = max {
        failures.extend(compared("MaxSize", v, preferred.unwrap_or(0.0), true));
        failures.extend(compared("MaxSize", v, limit, false));
    }
    failures
}

// --- quality profiles

/// `QualityItemsValidator.ValidItems`, every rule that fails in its order.
pub(crate) fn quality_items_failures(
    personality: Personality,
    items: &[ProfileItem],
    sent: &Value,
) -> Vec<ValidationFailure> {
    let named = |i: &ProfileItem| i.name.as_deref().is_some_and(|n| !n.trim().is_empty());
    let group = |i: &ProfileItem| i.id.is_some_and(|id| id > 0);
    let unique = |mut ids: Vec<i64>| {
        let all = ids.len();
        ids.sort_unstable();
        ids.dedup();
        ids.len() == all
    };
    let group_ids: Vec<i64> = items.iter().filter(|i| group(i)).filter_map(|i| i.id).collect();
    let qualities: Vec<i64> = items
        .iter()
        .flat_map(|i| {
            if group(i) {
                i.items.iter().filter_map(|q| q.quality).collect()
            } else {
                Vec::from_iter(i.quality)
            }
        })
        .collect();
    let mut failures = Vec::new();
    if items.is_empty() {
        failures.push(ValidationFailure::not_empty("Items", sent.clone()));
    }
    for (failed, code, message) in [
        (
            !items.iter().any(|i| i.allowed),
            "AllowedValidator`1",
            "Must contain at least one allowed quality",
        ),
        (
            items.iter().any(|i| named(i) && i.quality.is_some()),
            "QualityNameValidator`1",
            "Individual qualities should not be named",
        ),
        (
            items.iter().any(|i| named(i) && i.items.len() <= 1),
            "GroupItemValidator`1",
            "Groups must contain multiple qualities",
        ),
        (
            items.iter().any(|i| i.quality.is_none() && !group(i)),
            "ItemGroupIdValidator`1",
            "Groups must have an ID",
        ),
        (
            !unique(group_ids),
            "UniqueIdValidator`1",
            "Groups must have a unique ID",
        ),
        (
            !unique(qualities.clone()),
            "UniqueQualityIdValidator`1",
            "Qualities can only be used once",
        ),
        (
            known_qualities(personality)
                .iter()
                .any(|q| !qualities.contains(q)),
            "AllQualitiesValidator`1",
            "Must contain all qualities",
        ),
        (
            items.iter().any(|i| i.quality.is_none() && !named(i)),
            "ItemGroupNameValidator`1",
            "Groups must have a name",
        ),
    ] {
        // No list fails every rule on it.
        if failed || sent.is_null() {
            failures.push(rule("Items", code, message, sent.clone()));
        }
    }
    failures
}

/// `Quality.FindById` refuses a quality the application does not have.
fn check_quality(personality: Personality, id: &Value) -> ApiResult<()> {
    match id.as_i64() {
        Some(id) if id != 0 && !known_qualities(personality).contains(&id) => Err(ApiError::BadRequest(
            "ID does not match a known quality (Parameter 'id')".into(),
        )),
        _ => Ok(()),
    }
}

/// The quality definitions sent to be saved: their sizes and qualities.
pub(crate) fn check_quality_definitions(personality: Personality, sent: &[Value]) -> ApiResult<()> {
    check(
        sent.iter()
            .flat_map(|d| quality_definition_failures(personality, d))
            .collect(),
    )?;
    sent.iter()
        .try_for_each(|d| check_quality(personality, &d["quality"]["id"]))
}

/// What can be left out of a request and not of the row: the resource, the
/// member and the column of the original.
const NOT_NULL: [(&str, &str, &str); 11] = [
    ("album", "foreignAlbumId", "Albums.ForeignAlbumId"),
    ("collection", "rootFolderPath", "Collections.RootFolderPath"),
    ("customfilter", "type", "CustomFilters.Type"),
    ("customfilter", "label", "CustomFilters.Label"),
    ("downloadclient", "categories", "DownloadClients.Categories"),
    ("episodefile", "quality", "EpisodeFiles.Quality"),
    ("moviefile", "quality", "MovieFiles.Quality"),
    ("moviefile", "languages", "MovieFiles.Languages"),
    ("qualitydefinition", "quality", "QualityDefinitions.Quality"),
    ("qualitydefinition", "title", "QualityDefinitions.Title"),
    ("trackfile", "quality", "TrackFiles.Quality"),
];

/// The original's 409 for a resource, saved at `path`, without one of them.
pub(crate) fn missing_column(personality: Personality, path: &str, body: &Value) -> Option<ApiError> {
    let (resource, id) = path[1..].split_once('/').unwrap_or((&path[1..], "0"));
    // The others are edits of several, which name what they change.
    id.parse::<i64>().ok()?;
    let (_, _, column) = NOT_NULL.iter().find(|(name, member, _)| {
        *name == resource
            && body[member].is_null()
            // A new album has a rule on it, which comes first.
            && (*name != "album" || id != "0")
            // Prowlarr's alone, whose list is empty when it is left out.
            && (*member != "categories" || personality == Personality::Prowlarr && body.get(member).is_some())
    })?;
    Some(crate::error::database_conflict(&format!(
        "constraint failed\nNOT NULL constraint failed: {column}"
    )))
}

/// The table's unique index on a quality two definitions would have: the
/// original's 409.
pub(crate) fn quality_taken(e: anyhow::Error) -> ApiError {
    if format!("{e:#}").contains("UNIQUE constraint failed: quality_definitions.quality_id") {
        return crate::error::database_conflict(
            "constraint failed\nUNIQUE constraint failed: QualityDefinitions.Quality",
        );
    }
    ApiError::Internal(e)
}

/// The quality of each episode, movie or track file sent to be saved.
pub(crate) fn check_file_qualities(personality: Personality, sent: &[Value]) -> ApiResult<()> {
    sent.iter()
        .try_for_each(|f| check_quality(personality, &f["quality"]["quality"]["id"]))
}

/// `Language.All.Any(o => o.Id == value)`, then at least 1, on the
/// language of the UI (Sonarr, Lidarr); `last` is the last language.
pub(crate) fn ui_language_failures(
    personality: Personality,
    language: i64,
    last: i64,
) -> Vec<ValidationFailure> {
    let mut failures = Vec::new();
    // Original is -2 and Any -1, which Sonarr's list does not have.
    let any = personality == Personality::Sonarr && language == -1;
    if any || !(-2..=last).contains(&language) {
        failures.push(ValidationFailure::bare("UILanguage", "Invalid UI Language value"));
    }
    failures.extend(at_least("UILanguage", language, 1).map(|mut f| {
        f.error_message = "The UI Language value cannot be less than 1".into();
        f
    }));
    failures
}

/// `IsValidPath` on the script that imports, when one is used.
pub(crate) fn script_import_failure(body: &Value) -> Option<ValidationFailure> {
    let script = body["scriptImportPath"].as_str().unwrap_or("");
    (body["useScriptImport"].as_bool() == Some(true) && !script.starts_with('/')).then(|| {
        let mut f = rule(
            "ScriptImportPath",
            "PathValidator",
            &format!("Invalid Path: '{script}'"),
            json!(script),
        );
        f.placeholders = vec![("path".into(), json!(script))];
        f
    })
}

/// The sum of the scores is an `int` the original adds up with a check.
pub(crate) fn check_scores(items: &[unarr_core::model::ProfileFormatItem]) -> ApiResult<()> {
    let positive: i64 = items.iter().map(|i| i.score.max(0)).sum();
    if positive > i64::from(i32::MAX) {
        return Err(ApiError::BadRequest(
            "Arithmetic operation resulted in an overflow.".into(),
        ));
    }
    Ok(())
}

/// `Quality.All`.
fn known_qualities(personality: Personality) -> Vec<i64> {
    match personality {
        Personality::Radarr => unarr_core::movies::quality::MovieQuality::all()
            .map(|q| q.id)
            .collect(),
        Personality::Lidarr => unarr_core::music::quality::ALL.iter().map(|q| q.id).collect(),
        Personality::Sonarr | Personality::Prowlarr => unarr_core::quality::SONARR_QUALITIES
            .iter()
            .map(|d| d.quality.id)
            .collect(),
    }
}

// --- specifications (custom formats, auto tagging)

/// What a condition's settings must be (`*SpecificationValidator`).
enum Demand {
    /// `NotEmpty()`: neither blank, nor 0, nor an empty list.
    NotEmpty(&'static str),
    /// `NotEmpty().WithMessage(...)`.
    NotEmptySaying(&'static str, &'static str),
    AtLeast(&'static str, f64),
    MoreThan(&'static str, f64),
    /// `GreaterThan(c => c.Min)`.
    MoreThanMin(&'static str),
    /// `GreaterThanOrEqualTo(c => c.Min)`.
    AtLeastMin(&'static str),
    /// One of the options of the field, named as its message names it.
    Option(&'static str, &'static str),
    /// `IsInEnum()`.
    InEnum(&'static str),
    /// `IsValidPath()`.
    Path(&'static str),
}

/// The demands of one implementation, in the order of its validator.
fn demands(personality: Personality, kind: SchemaKind, implementation: &str) -> Vec<Demand> {
    use Demand::*;
    let sonarr = personality == Personality::Sonarr;
    let format = matches!(kind, SchemaKind::CustomFormatSpecification);
    match implementation {
        "ReleaseTitleSpecification" | "ReleaseGroupSpecification" | "EditionSpecification" => {
            vec![NotEmptySaying("value", "Regex Pattern must not be empty")]
        }
        "LanguageSpecification" => vec![Option("value", "Language")],
        "IndexerFlagSpecification" => vec![NotEmpty("value"), Option("value", "indexer flag")],
        "ReleaseTypeSpecification" => vec![Option("value", "release type")],
        "ResolutionSpecification" | "SourceSpecification" if sonarr => vec![NotEmpty("value")],
        "ResolutionSpecification" => vec![Option("value", "resolution")],
        "SourceSpecification" => vec![Option("value", "source")],
        "QualityModifierSpecification" => vec![Option("value", "quality modifier")],
        "SizeSpecification" => vec![AtLeast("min", 0.0), MoreThanMin("max")],
        "YearSpecification" => vec![
            NotEmpty("min"),
            MoreThan("min", 0.0),
            NotEmpty("max"),
            AtLeastMin("max"),
        ],
        "RuntimeSpecification" => vec![AtLeast("min", 0.0), NotEmpty("max"), AtLeastMin("max")],
        // Radarr's alone has a validator.
        "StatusSpecification" if personality == Personality::Radarr => vec![Option("status", "status type")],
        "GenreSpecification" | "KeywordSpecification" | "StudioSpecification" if !format => {
            vec![NotEmpty("value")]
        }
        "OriginalLanguageSpecification" => vec![AtLeast("value", 0.0)],
        "QualityProfileSpecification" | "MetadataProfileSpecification" | "TagSpecification" => {
            vec![MoreThan("value", 0.0)]
        }
        "RootFolderSpecification" => vec![Path("value")],
        "SeriesTypeSpecification" => vec![InEnum("value")],
        _ => Vec::new(),
    }
}

/// `spec.Validate()` over the conditions of a custom format or an auto
/// tagging rule: the failures of the first condition that has any. A
/// condition of an implementation the original does not have, which it
/// cannot build, is refused too.
pub(crate) fn check_specifications(
    personality: Personality,
    kind: SchemaKind,
    specs: &Value,
) -> ApiResult<()> {
    for spec in specs.as_array().into_iter().flatten() {
        let implementation = spec["implementation"].as_str().unwrap_or("");
        let Some(schema) = schemas::lookup(personality, kind, implementation) else {
            return Err(ApiError::BadRequest(format!(
                "Unknown implementation {implementation:?}"
            )));
        };
        // A condition without fields of its own is built without a look at them.
        let fields = match schema["fields"].as_array() {
            Some(own) if own.is_empty() => &Value::Null,
            _ => schemas::sent_fields(spec)?,
        };
        let settings = schemas::read_fields(personality, schema, fields, None)?;
        let failures: Vec<_> = demands(personality, kind, implementation)
            .iter()
            .filter_map(|demand| unmet(demand, schema, &settings))
            .collect();
        if !failures.is_empty() {
            return Err(ApiError::Validation(failures));
        }
    }
    Ok(())
}

fn unmet(demand: &Demand, schema: &Value, settings: &Value) -> Option<ValidationFailure> {
    // A number sent as text is read as the number.
    let size = |key: &str| {
        let value = &settings[key];
        value
            .as_f64()
            .or_else(|| value.as_str()?.trim().parse().ok())
            .unwrap_or(0.0)
    };
    let said = |key: &str, message: String| {
        ValidationFailure::setting(&upper_first(key), &message, settings[key].clone())
    };
    let name = |key: &str| display_name(&upper_first(key));
    let empty = |key: &str| match &settings[key] {
        Value::Null => true,
        Value::String(s) => s.trim().is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Number(n) => n.as_f64() == Some(0.0),
        _ => false,
    };
    let option = |key: &str| {
        schema["fields"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["name"] == key)
            .flat_map(|f| f["selectOptions"].as_array().into_iter().flatten())
            .any(|o| o["value"].as_f64() == Some(size(key)))
    };
    match *demand {
        Demand::NotEmpty(key) => empty(key).then(|| said(key, format!("'{}' must not be empty.", name(key)))),
        Demand::NotEmptySaying(key, message) => empty(key).then(|| said(key, message.into())),
        Demand::AtLeast(key, bound) => (size(key) < bound).then(|| {
            said(
                key,
                format!(
                    "'{}' must be greater than or equal to '{}'.",
                    name(key),
                    number(bound)
                ),
            )
        }),
        Demand::MoreThan(key, bound) => (size(key) <= bound).then(|| {
            said(
                key,
                format!("'{}' must be greater than '{}'.", name(key), number(bound)),
            )
        }),
        Demand::MoreThanMin(key) => (size(key) <= size("min")).then(|| {
            said(
                key,
                format!("'{}' must be greater than '{}'.", name(key), number(size("min"))),
            )
        }),
        Demand::AtLeastMin(key) => (size(key) < size("min")).then(|| {
            said(
                key,
                format!(
                    "'{}' must be greater than or equal to '{}'.",
                    name(key),
                    number(size("min"))
                ),
            )
        }),
        Demand::Option(key, what) => (!option(key)).then(|| {
            ValidationFailure::error(
                &upper_first(key),
                &format!("Invalid {what} condition value: {}", number(size(key))),
            )
        }),
        Demand::InEnum(key) => (!option(key)).then(|| {
            said(
                key,
                format!(
                    "'{}' has a range of values which does not include '{}'.",
                    name(key),
                    number(size(key))
                ),
            )
        }),
        Demand::Path(key) => {
            let path = settings[key].as_str().unwrap_or("");
            (!path.starts_with('/')).then(|| said(key, format!("Invalid Path: '{path}'")))
        }
    }
}
