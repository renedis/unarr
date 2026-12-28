//! Auto tagging (`NzbDrone.Core.AutoTagging`): the rules that add tags to,
//! and take them from, a series, a movie or an artist by what it is, applied
//! whenever it is refreshed and, but for an artist, edited.

use std::collections::BTreeMap;

use rusqlite::Connection;
use serde_json::Value;

use crate::model::{AutoTagging, Series, SeriesStatus, SeriesType};
use crate::movies::model::Movie;
use crate::music::store::Artist;
use crate::store;

/// `AutoTaggingChanges`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct TagChanges {
    pub add: Vec<i64>,
    pub remove: Vec<i64>,
}

/// What the conditions look at. What a kind of title does not have stays
/// empty: its application has no condition for it.
#[derive(Debug, Default)]
pub struct Traits<'a> {
    title: &'a str,
    path: &'a str,
    monitored: bool,
    quality_profile_id: i64,
    status: i64,
    genres: Vec<&'a str>,
    original_language_id: Option<i64>,
    year: Option<i64>,
    series_type: Option<i64>,
    keywords: &'a [String],
    runtime: Option<i64>,
    studio: Option<&'a str>,
    metadata_profile_id: Option<i64>,
}

/// A title the rules are applied to.
pub trait Tagged {
    fn traits(&self) -> Traits<'_>;
    fn tags(&mut self) -> &mut Vec<i64>;
}

impl Tagged for Series {
    fn traits(&self) -> Traits<'_> {
        Traits {
            title: &self.title,
            path: &self.path,
            monitored: self.monitored,
            quality_profile_id: self.quality_profile_id,
            status: status_code(self.status),
            genres: self.genres.iter().map(String::as_str).collect(),
            original_language_id: Some(self.original_language_id),
            year: Some(self.year),
            series_type: Some(series_type_code(self.series_type)),
            ..Traits::default()
        }
    }

    fn tags(&mut self) -> &mut Vec<i64> {
        &mut self.tags
    }
}

impl Tagged for Movie {
    fn traits(&self) -> Traits<'_> {
        let metadata = &self.metadata;
        Traits {
            title: &metadata.title,
            path: &self.path,
            monitored: self.monitored,
            quality_profile_id: self.quality_profile_id,
            status: metadata.status.number(),
            genres: metadata.genres.iter().map(String::as_str).collect(),
            original_language_id: Some(metadata.original_language_id),
            year: Some(metadata.year),
            keywords: &metadata.keywords,
            runtime: Some(metadata.runtime),
            studio: metadata.studio.as_deref(),
            ..Traits::default()
        }
    }

    fn tags(&mut self) -> &mut Vec<i64> {
        &mut self.tags
    }
}

impl Tagged for Artist {
    fn traits(&self) -> Traits<'_> {
        let genres = self.metadata.genres.as_array().map(Vec::as_slice);
        Traits {
            title: &self.metadata.name,
            path: &self.path,
            monitored: self.monitored,
            quality_profile_id: self.quality_profile_id,
            status: self.metadata.status,
            genres: genres
                .unwrap_or_default()
                .iter()
                .filter_map(Value::as_str)
                .collect(),
            metadata_profile_id: Some(self.metadata_profile_id),
            ..Traits::default()
        }
    }

    fn tags(&mut self) -> &mut Vec<i64> {
        &mut self.tags
    }
}

/// `SeriesTypes`, as the specification stores it.
fn series_type_code(t: SeriesType) -> i64 {
    match t {
        SeriesType::Standard => 0,
        SeriesType::Daily => 1,
        SeriesType::Anime => 2,
    }
}

/// `SeriesStatusType`.
fn status_code(s: SeriesStatus) -> i64 {
    match s {
        SeriesStatus::Deleted => -1,
        SeriesStatus::Continuing => 0,
        SeriesStatus::Ended => 1,
        SeriesStatus::Upcoming => 2,
    }
}

/// A number field, which a hand-edited rule may hold as text.
fn number(v: &Value) -> Option<i64> {
    v.as_i64().or_else(|| v.as_str()?.trim().parse().ok())
}

/// Whether one of the texts of a condition is one of the title's, in any case.
fn names_one_of<'a>(value: &Value, mut texts: impl Iterator<Item = &'a str>) -> bool {
    let wanted: Vec<String> = match value {
        Value::Array(a) => a
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_lowercase)
            .collect(),
        Value::String(s) => vec![s.to_lowercase()],
        _ => Vec::new(),
    };
    texts.any(|t| wanted.contains(&t.to_lowercase()))
}

/// Whether a number lies in a condition's `min` and `max`, both included.
fn between(body: &Value, n: Option<i64>) -> bool {
    match (number(&body["min"]), number(&body["max"]), n) {
        (Some(min), Some(max), Some(n)) => (min..=max).contains(&n),
        _ => false,
    }
}

/// Whether a condition's number is the title's; never when it has none.
fn is_number(value: &Value, n: Option<i64>) -> bool {
    n.is_some() && number(value) == n
}

/// `IsSatisfiedByWithoutNegate` of each specification, by its type name.
fn satisfied(kind: &str, body: &Value, title: &Traits<'_>, tags: &[i64], root_folder_path: &str) -> bool {
    let value = &body["value"];
    match kind {
        "GenreSpecification" => names_one_of(value, title.genres.iter().copied()),
        "KeywordSpecification" => names_one_of(value, title.keywords.iter().map(String::as_str)),
        "StudioSpecification" => names_one_of(value, title.studio.into_iter()),
        "MonitoredSpecification" => title.monitored,
        "OriginalLanguageSpecification" => is_number(value, title.original_language_id),
        "QualityProfileSpecification" => is_number(value, Some(title.quality_profile_id)),
        "MetadataProfileSpecification" => is_number(value, title.metadata_profile_id),
        "RootFolderSpecification" => value
            .as_str()
            .is_some_and(|v| crate::mediafiles::path_equals(root_folder_path, v)),
        "SeriesTypeSpecification" => is_number(value, title.series_type),
        "StatusSpecification" => is_number(&body["status"], Some(title.status)),
        "TagSpecification" => number(value).is_some_and(|t| tags.contains(&t)),
        "YearSpecification" => between(body, title.year),
        "RuntimeSpecification" => between(body, title.runtime),
        _ => false,
    }
}

/// The rules that give the tag and, with `conditions`, those that look at it:
/// `TagService.GetAutoTagIds`, which only the list of all tags asks.
pub fn rules_with_tag(rules: &[AutoTagging], tag: i64, conditions: bool) -> Vec<i64> {
    let looks_at_it = |rule: &AutoTagging| {
        let conditions = rule.specifications.as_array().map(Vec::as_slice);
        conditions.unwrap_or_default().iter().any(|condition| {
            condition["type"] == "TagSpecification" && number(&condition["body"]["value"]) == Some(tag)
        })
    };
    rules
        .iter()
        .filter(|rule| rule.tags.contains(&tag) || (conditions && looks_at_it(rule)))
        .map(|rule| rule.id)
        .collect()
}

/// `AutoTaggingService.GetTagChanges`: a rule matches when every group of
/// specifications of one type does (`SpecificationMatchesGroup.DidMatch`:
/// no required one failing, and not all of them failing); its tags are
/// then added, or removed when it does not match and says so.
pub fn tag_changes(
    rules: &[AutoTagging],
    title: &Traits<'_>,
    tags: &[i64],
    root_folder_path: &str,
) -> TagChanges {
    let mut changes = TagChanges::default();
    for rule in rules {
        let mut groups: BTreeMap<&str, Vec<(bool, bool)>> = BTreeMap::new();
        for spec in rule
            .specifications
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or_default()
        {
            let kind = spec["type"].as_str().unwrap_or("");
            let body = &spec["body"];
            let mut matched = satisfied(kind, body, title, tags, root_folder_path);
            if body["negate"].as_bool().unwrap_or(false) {
                matched = !matched;
            }
            groups
                .entry(kind)
                .or_default()
                .push((body["required"].as_bool().unwrap_or(false), matched));
        }
        let all_match = groups.values().all(|group| {
            !(group.iter().any(|(required, matched)| *required && !*matched)
                || group.iter().all(|(_, matched)| !*matched))
        });
        if all_match {
            changes.add.extend(rule.tags.iter().filter(|t| !tags.contains(t)));
        } else if rule.remove_tags_automatically {
            changes.remove.extend(rule.tags.iter());
        }
    }
    changes
}

/// `UpdateTags`: the title's tags after the rules, removals first; whether
/// they changed.
pub fn apply(rules: &[AutoTagging], title: &mut impl Tagged, root_folder_path: &str) -> bool {
    if rules.is_empty() {
        return false;
    }
    let before = title.tags().clone();
    let changes = tag_changes(rules, &title.traits(), &before, root_folder_path);
    let tags = title.tags();
    tags.retain(|t| !changes.remove.contains(t));
    for tag in changes.add {
        if !tags.contains(&tag) {
            tags.push(tag);
        }
    }
    let added = tags.iter().filter(|t| !before.contains(t)).count();
    let removed = before.iter().filter(|t| !tags.contains(t)).count();
    let name = title.traits().title;
    if added + removed > 0 {
        tracing::debug!("Updated tags for '{name}'. Added: {added}, Removed: {removed}");
    } else {
        tracing::debug!("Tags not updated for '{name}'");
    }
    added + removed > 0
}

/// What the rules need from the database: the rules and the root folders.
pub struct Rules {
    rules: Vec<AutoTagging>,
    root_folders: Vec<String>,
}

impl Rules {
    pub fn load(conn: &Connection) -> anyhow::Result<Rules> {
        let rules = store::providers::list_auto_tagging(conn)?;
        let root_folders = if rules.is_empty() {
            Vec::new()
        } else {
            store::catalog::list_root_folders(conn)?
                .into_iter()
                .map(|r| r.path)
                .collect()
        };
        Ok(Rules { rules, root_folders })
    }

    /// Apply the rules to a title in memory; whether its tags changed.
    pub fn apply(&self, title: &mut impl Tagged) -> bool {
        if self.rules.is_empty() {
            return false;
        }
        let root = crate::mediafiles::best_root_folder_path(title.traits().path, &self.root_folders);
        apply(&self.rules, title, &root)
    }
}

/// The rules applied to a stored movie, its tags written when they changed
/// (the refresh's `UpdateTags`); whether they did.
pub fn update_stored_movie(conn: &Connection, movie_id: i64) -> anyhow::Result<bool> {
    let rules = Rules::load(conn)?;
    let Some(mut movie) = crate::movies::store::get_movie(conn, movie_id)? else {
        return Ok(false);
    };
    let changed = rules.apply(&mut movie);
    if changed {
        // `UpdateMovie` applies them again: a condition may look at a tag the
        // first time gave.
        rules.apply(&mut movie);
        crate::movies::store::set_tags(conn, movie_id, &movie.tags)?;
    }
    Ok(changed)
}

/// The same for a stored artist.
pub fn update_stored_artist(conn: &Connection, artist_id: i64) -> anyhow::Result<bool> {
    let rules = Rules::load(conn)?;
    let Some(mut artist) = crate::music::store::get_artist(conn, artist_id)? else {
        return Ok(false);
    };
    let changed = rules.apply(&mut artist);
    if changed {
        crate::music::store::set_artist_tags(conn, artist_id, &artist.tags)?;
    }
    Ok(changed)
}

/// The rules applied to a stored series, its tags written when they
/// changed (the refresh's `UpdateTags`). Returns the series when they did.
pub fn update_stored(conn: &Connection, series_id: i64) -> anyhow::Result<Option<Series>> {
    let rules = Rules::load(conn)?;
    if rules.rules.is_empty() {
        return Ok(None);
    }
    let Some(mut series) = store::series::get(conn, series_id)? else {
        return Ok(None);
    };
    if !rules.apply(&mut series) {
        return Ok(None);
    }
    // `UpdateSeries` applies them again, as with a movie.
    rules.apply(&mut series);
    store::series::set_tags(conn, series.id, &series.tags)?;
    Ok(Some(series))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn series() -> Series {
        let mut s = crate::decision::testing::series(1, "Frieren", 4);
        s.path = "/tv/Frieren".into();
        s.genres = vec!["Animation".into(), "Fantasy".into()];
        s.series_type = SeriesType::Anime;
        s.status = SeriesStatus::Continuing;
        s.year = 2023;
        s.quality_profile_id = 4;
        s.original_language_id = 8;
        s.monitored = true;
        s.tags = vec![7];
        s
    }

    fn rule(tags: &[i64], remove: bool, specs: Value) -> AutoTagging {
        AutoTagging {
            id: 1,
            name: "rule".into(),
            remove_tags_automatically: remove,
            tags: tags.to_vec(),
            specifications: specs,
        }
    }

    fn spec(kind: &str, body: Value) -> Value {
        json!({"type": kind, "body": body})
    }

    fn changes(rules: &[AutoTagging], series: &Series) -> TagChanges {
        tag_changes(rules, &series.traits(), &series.tags, "/tv")
    }

    #[test]
    fn every_specification_reads_its_field() {
        let s = series();
        let cases = [
            ("GenreSpecification", json!({"value": ["fantasy"]}), true),
            ("GenreSpecification", json!({"value": ["Drama"]}), false),
            ("MonitoredSpecification", json!({}), true),
            ("OriginalLanguageSpecification", json!({"value": 8}), true),
            ("OriginalLanguageSpecification", json!({"value": 1}), false),
            ("QualityProfileSpecification", json!({"value": 4}), true),
            ("RootFolderSpecification", json!({"value": "/tv/"}), true),
            ("RootFolderSpecification", json!({"value": "/anime"}), false),
            ("SeriesTypeSpecification", json!({"value": 2}), true),
            ("SeriesTypeSpecification", json!({"value": 0}), false),
            ("StatusSpecification", json!({"status": 0}), true),
            ("StatusSpecification", json!({"status": 1}), false),
            ("TagSpecification", json!({"value": 7}), true),
            ("TagSpecification", json!({"value": 8}), false),
            ("YearSpecification", json!({"min": 2020, "max": 2023}), true),
            ("YearSpecification", json!({"min": 2024, "max": 2030}), false),
            ("NoSuchSpecification", json!({"value": 1}), false),
        ];
        for (kind, body, expected) in cases {
            assert_eq!(
                satisfied(kind, &body, &s.traits(), &s.tags, "/tv"),
                expected,
                "{kind} {body}"
            );
        }
    }

    #[test]
    fn a_movie_and_an_artist_have_conditions_of_their_own() {
        let mut movie = crate::movies::decision::testing::movie(1, "Heat", 1995);
        movie.metadata.status = crate::movies::model::MovieStatus::Released;
        movie.metadata.keywords = vec!["Heist".into()];
        movie.metadata.studio = Some("Regency".into());
        movie.metadata.runtime = 170;
        let cases = [
            ("KeywordSpecification", json!({"value": ["heist", "x"]}), true),
            ("KeywordSpecification", json!({"value": ["x"]}), false),
            ("StudioSpecification", json!({"value": ["REGENCY"]}), true),
            ("StudioSpecification", json!({"value": []}), false),
            ("RuntimeSpecification", json!({"min": 120, "max": 170}), true),
            ("RuntimeSpecification", json!({"min": 171, "max": 999}), false),
            ("YearSpecification", json!({"min": 1995, "max": 1995}), true),
            ("StatusSpecification", json!({"status": 3}), true),
            ("StatusSpecification", json!({"status": 2}), false),
            ("MetadataProfileSpecification", json!({"value": 0}), false),
        ];
        for (kind, body, expected) in cases {
            let found = satisfied(kind, &body, &movie.traits(), &movie.tags, "/movies");
            assert_eq!(found, expected, "{kind} {body}");
        }
    }

    #[test]
    fn a_matching_rule_adds_the_tags_the_series_lacks() {
        let s = series();
        let rules = [rule(
            &[7, 9],
            false,
            json!([spec("SeriesTypeSpecification", json!({"value": 2}))]),
        )];
        let changes = changes(&rules, &s);
        assert_eq!(changes.add, [9]);
        assert!(changes.remove.is_empty());
    }

    #[test]
    fn a_rule_that_looks_at_a_tag_counts_in_the_list_of_tags_alone() {
        let rules = [rule(
            &[9],
            false,
            json!([spec("TagSpecification", json!({"value": 7}))]),
        )];
        let id = rules[0].id;
        assert_eq!(rules_with_tag(&rules, 9, false), [id]);
        assert_eq!(rules_with_tag(&rules, 7, true), [id]);
        assert!(rules_with_tag(&rules, 7, false).is_empty());
        assert!(rules_with_tag(&rules, 8, true).is_empty());
    }

    #[test]
    fn a_failing_rule_removes_only_when_it_says_so() {
        let mut s = series();
        let specs = json!([spec("SeriesTypeSpecification", json!({"value": 0}))]);
        assert!(!apply(&[rule(&[7], false, specs.clone())], &mut s, "/tv"));
        assert_eq!(s.tags, vec![7]);
        assert!(apply(&[rule(&[7], true, specs)], &mut s, "/tv"));
        assert!(s.tags.is_empty());
    }

    #[test]
    fn negate_inverts_and_required_must_hold() {
        let s = series();
        // Two genre conditions: one of a type is enough...
        let either = json!([
            spec("GenreSpecification", json!({"value": ["Drama"]})),
            spec("GenreSpecification", json!({"value": ["Fantasy"]})),
        ]);
        assert_eq!(changes(&[rule(&[9], false, either)], &s).add.len(), 1);
        // ...unless the failing one is required.
        let required = json!([
            spec(
                "GenreSpecification",
                json!({"value": ["Drama"], "required": true})
            ),
            spec("GenreSpecification", json!({"value": ["Fantasy"]})),
        ]);
        assert!(changes(&[rule(&[9], false, required)], &s).add.is_empty());
        // Every type present has to match.
        let both = json!([
            spec("GenreSpecification", json!({"value": ["Fantasy"]})),
            spec("YearSpecification", json!({"min": 1990, "max": 1999})),
        ]);
        assert!(changes(&[rule(&[9], false, both)], &s).add.is_empty());
        let negated = json!([spec(
            "YearSpecification",
            json!({"min": 1990, "max": 1999, "negate": true})
        )]);
        assert_eq!(changes(&[rule(&[9], false, negated)], &s).add.len(), 1);
    }

    #[test]
    fn a_refresh_applies_the_rules_until_a_tag_they_gave_counts() {
        let db = crate::db::Db::open_in_memory_for(crate::Personality::Radarr).unwrap();
        db.call_blocking(|conn| {
            let mut movie = crate::movies::decision::testing::movie(1, "Heat", 1995);
            movie.tags = vec![];
            crate::movies::store::insert_metadata(conn, &movie.metadata)?;
            crate::movies::store::insert_movie(conn, &movie)?;
            // The first looks at the tag the second gives.
            for (tag, kind, body) in [
                (2, "TagSpecification", json!({"value": 1})),
                (1, "YearSpecification", json!({"min": 1995, "max": 1995})),
            ] {
                let mut rule = rule(&[tag], false, json!([spec(kind, body)]));
                rule.id = tag;
                store::providers::insert_auto_tagging(conn, &rule)?;
            }
            assert!(update_stored_movie(conn, 1)?);
            let tags = crate::movies::store::get_movie(conn, 1)?.unwrap().tags;
            assert_eq!(tags, [1, 2]);
            assert!(!update_stored_movie(conn, 1)?, "nothing left to change");
            Ok(())
        })
        .unwrap();
    }

    #[test]
    fn a_rule_without_specifications_matches() {
        // `All` over no group is true, as in the originals.
        let s = series();
        assert_eq!(changes(&[rule(&[9], false, json!([]))], &s).add.len(), 1);
    }

    #[test]
    fn removals_come_before_additions() {
        // One rule takes the tag away, another gives it back: it stays.
        let mut s = series();
        let rules = [
            rule(
                &[7],
                true,
                json!([spec("SeriesTypeSpecification", json!({"value": 0}))]),
            ),
            rule(&[7, 9], false, json!([spec("MonitoredSpecification", json!({}))])),
        ];
        assert!(apply(&rules, &mut s, "/tv"));
        // 7 was on the series, so the matching rule does not list it to add
        // (`GetTagChanges` skips tags the series has) and the removal wins.
        assert_eq!(s.tags, vec![9]);
    }

    #[test]
    fn a_stored_series_gets_its_tags_and_keeps_its_cast() {
        use crate::model::{ProfileItem, QualityProfile, RootFolder, Tag};
        use crate::store::catalog;
        let db = crate::db::Db::open_in_memory().unwrap();
        db.call_blocking(|conn| {
            for (id, label) in [(1, "drama"), (2, "main")] {
                catalog::insert_tag(
                    conn,
                    &Tag {
                        id,
                        label: label.into(),
                    },
                )?;
            }
            catalog::insert_quality_profile(
                conn,
                &QualityProfile {
                    id: 1,
                    name: "Any".into(),
                    cutoff: 1,
                    upgrade_allowed: false,
                    items: vec![ProfileItem {
                        id: None,
                        name: None,
                        quality: Some(1),
                        items: vec![],
                        allowed: true,
                    }],
                    format_items: vec![],
                    min_format_score: 0,
                    cutoff_format_score: 0,
                    min_upgrade_format_score: 1,
                },
            )?;
            catalog::insert_root_folder(
                conn,
                &RootFolder {
                    id: 1,
                    path: "/data/tv".into(),
                },
            )?;
            let mut stored = crate::store::series::tests::sample(1);
            stored.actors = json!([{"name": "Nathan Fillion", "character": "Mal"}]);
            crate::store::series::insert(conn, &stored)?;

            // No rule: nothing to do.
            assert_eq!(update_stored(conn, 1)?, None);

            store::providers::insert_auto_tagging(
                conn,
                &rule(
                    &[2],
                    false,
                    json!([spec("RootFolderSpecification", json!({"value": "/data/tv"}))]),
                ),
            )?;
            let updated = update_stored(conn, 1)?.expect("the rule matches");
            assert_eq!(updated.tags, vec![1, 2]);
            let read = crate::store::series::get(conn, 1)?.unwrap();
            assert_eq!(read.tags, vec![1, 2]);
            assert_eq!(read.actors, stored.actors);
            // A second pass changes nothing.
            assert_eq!(update_stored(conn, 1)?, None);

            // An edit goes through the rules too: taking the tag away by
            // hand does not last while the rule matches.
            let edit = crate::tv::series::SeriesEdit {
                id: read.id,
                tvdb_id: read.tvdb_id,
                path: read.path.clone(),
                quality_profile_id: read.quality_profile_id,
                season_folder: read.season_folder,
                monitored: read.monitored,
                monitor_new_items: read.monitor_new_items,
                series_type: read.series_type,
                tags: vec![1],
                seasons: read.seasons.clone(),
            };
            let (_, after) = crate::tv::series::update(conn, &edit)?.unwrap();
            assert_eq!(after.tags, vec![1, 2]);
            Ok(())
        })
        .unwrap();
    }
}
