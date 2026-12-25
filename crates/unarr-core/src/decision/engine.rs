//! `DownloadDecisionMaker` and `DownloadDecisionPriorizationService`.

use std::cmp::Ordering;
use std::collections::HashMap;
use std::sync::Arc;

use chrono::{DateTime, Utc};

use crate::decision::lookup::{Catalog, Lookup, ProperDownloadTypes};
use crate::decision::specs::{self, Context, Priority, Subject, SPECIFICATIONS};
use crate::decision::{
    formats, mapping, scene, Decision, Rejection, RejectionReason, ReleaseSource, RemoteEpisode,
    SearchCriteria, SeedConfiguration,
};
use crate::indexers::rss::ReleaseInfo;
use crate::model::{Episode, Protocol, Series, SeriesType};
use crate::parser;
use crate::profile;

/// What the decisions are made for.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DecisionInput<'a> {
    Rss,
    /// `POST /release/push`.
    Push,
    Search(&'a SearchCriteria),
}

/// `GetRssDecision` / `GetSearchDecision`: one decision per release, in
/// the order the releases came.
pub fn decide(
    catalog: &Catalog,
    lookup: &dyn Lookup,
    now: DateTime<Utc>,
    releases: Vec<ReleaseInfo>,
    input: DecisionInput<'_>,
) -> Vec<Decision> {
    let search = match input {
        DecisionInput::Search(s) => Some(s),
        _ => None,
    };
    let ctx = Context { catalog, lookup, now };
    if releases.is_empty() {
        tracing::info!("No results found");
    } else {
        tracing::info!(count = releases.len(), "Processing releases");
    }
    let total = releases.len();
    let mut decisions = Vec::with_capacity(total);
    let mut shared = Shared::default();
    for (i, report) in releases.into_iter().enumerate() {
        tracing::trace!(n = i + 1, total, "processing release");
        tracing::debug!(
            title = report.title,
            indexer = report.indexer,
            "processing release"
        );
        let mut decision = decide_one(&ctx, report, search, &mut shared);
        decision.remote.release_source = match input {
            DecisionInput::Push => ReleaseSource::ReleasePush,
            DecisionInput::Rss => ReleaseSource::Rss,
            DecisionInput::Search(s) => {
                if s.interactive_search {
                    ReleaseSource::InteractiveSearch
                } else if s.user_invoked_search {
                    ReleaseSource::UserInvokedSearch
                } else {
                    ReleaseSource::Search
                }
            }
        };
        if decision.rejections.is_empty() {
            tracing::debug!(title = decision.remote.release.title, "release accepted");
        } else {
            let reasons: Vec<String> = decision.rejections.iter().map(|r| r.to_string()).collect();
            tracing::debug!(
                title = decision.remote.release.title,
                reasons = reasons.join(", "),
                "release rejected"
            );
        }
        decisions.push(decision);
    }
    decisions
}

/// What a batch decided off the database thread is decided for: an owned
/// [`DecisionInput`], to cross to the thread.
#[derive(Debug, Clone)]
pub enum BatchInput {
    Rss,
    Search(Box<SearchCriteria>),
}

/// `GetRssDecision` / `GetSearchDecision` of a whole batch, off the
/// database thread: the catalog in one call, then each release's queries
/// in calls of their own ([`CallLookup`](crate::decision::lookup::CallLookup)),
/// so that the batch does not hold the thread, and every other request,
/// for as long as it is decided (issue #143). The decisions are those of
/// [`decide`] on one connection.
pub async fn decide_off_thread(
    db: &crate::db::Db,
    queue: Vec<crate::decision::QueuedRelease>,
    now: DateTime<Utc>,
    releases: Vec<ReleaseInfo>,
    input: BatchInput,
) -> anyhow::Result<Vec<Decision>> {
    let db = db.clone();
    tokio::task::spawn_blocking(move || {
        let catalog = db
            .call_blocking(move |conn| Catalog::load(conn, now))?
            .with_queue(queue);
        let lookup = crate::decision::lookup::CallLookup::new(db);
        let input = match &input {
            BatchInput::Rss => DecisionInput::Rss,
            BatchInput::Search(criteria) => DecisionInput::Search(criteria),
        };
        Ok(decide(&catalog, &lookup, now, releases, input))
    })
    .await?
}

/// The series and episode lists a batch has mapped its releases to, one
/// copy each: the decisions about one series, or about the same episodes
/// (every release of one episode, every pack of one season), and the
/// releases an interactive search keeps for a later grab, all point at it
/// instead of holding a copy apiece.
#[derive(Default)]
struct Shared {
    series: HashMap<i64, Arc<Series>>,
    episodes: HashMap<Vec<i64>, Arc<[Episode]>>,
    /// The titles parsed so far: the indexers of a search list the same
    /// release again and again, and parsing a title is most of what a
    /// decision costs once the lookups are indexed (issue #143). Parsing
    /// depends on the title and the day alone, both the same in a batch.
    parsed: HashMap<String, Option<parser::title::ParsedEpisodeInfo>>,
}

impl Shared {
    /// The shared copy of a series the mapping found. A series that differs
    /// from the copy kept under its id (the library changed during the
    /// batch) gets a copy of its own, so no decision sees another's series.
    fn series(&mut self, series: Arc<Series>) -> Arc<Series> {
        match self.series.get(&series.id) {
            Some(kept) if **kept == *series => Arc::clone(kept),
            _ => {
                self.series.insert(series.id, Arc::clone(&series));
                series
            }
        }
    }

    /// The shared copy of the episodes the mapping found, by their ids in
    /// order. A list that differs from the one kept under the same ids (an
    /// episode changed during the batch) gets a copy of its own.
    fn episodes(&mut self, episodes: Arc<[Episode]>) -> Arc<[Episode]> {
        if episodes.is_empty() {
            return episodes;
        }
        let ids: Vec<i64> = episodes.iter().map(|e| e.id).collect();
        match self.episodes.get(&ids) {
            Some(kept) if **kept == *episodes => Arc::clone(kept),
            _ => {
                self.episodes.insert(ids, Arc::clone(&episodes));
                episodes
            }
        }
    }
}

fn decide_one(
    ctx: &Context<'_>,
    report: ReleaseInfo,
    search: Option<&SearchCriteria>,
    shared: &mut Shared,
) -> Decision {
    match try_decide(ctx, report.clone(), search, shared) {
        Ok(Some(decision)) => decision,
        Ok(None) => {
            // Unparsable and no search: the originals yield nothing, but a
            // caller wants one decision per release, so it is an unparsed one.
            let mut remote = RemoteEpisode::new(report);
            remote.languages = Vec::new();
            Decision {
                remote,
                rejections: vec![Rejection::permanent(
                    RejectionReason::UnableToParse,
                    "Unable to parse release",
                )],
            }
        }
        Err(e) => {
            tracing::error!(error = %e, "couldn't process release");
            Decision {
                remote: RemoteEpisode::new(report),
                rejections: vec![Rejection::permanent(
                    RejectionReason::Error,
                    "Unexpected error processing release",
                )],
            }
        }
    }
}

fn try_decide(
    ctx: &Context<'_>,
    report: ReleaseInfo,
    search: Option<&SearchCriteria>,
    shared: &mut Shared,
) -> Result<Option<Decision>, mapping::MappingError> {
    let today = ctx.now.date_naive();
    let mut parsed = match shared.parsed.get(&report.title) {
        Some(p) => p.clone(),
        None => {
            let p = parser::parse_title_at(&report.title, today);
            shared.parsed.insert(report.title.clone(), p.clone());
            p
        }
    };
    if parsed.as_ref().is_none_or(|p| p.is_possible_special_episode()) {
        let special = mapping::parse_special_episode_title(
            ctx.lookup,
            parsed.as_ref(),
            &report.title,
            report.tvdb_id,
            report.tv_rage_id,
            report.imdb_id.as_deref(),
            search,
        )?;
        if special.is_some() {
            parsed = special;
        }
    }
    let mut decision: Option<Decision> = None;
    if let Some(p) = parsed.as_ref().filter(|p| !p.series_title.trim().is_empty()) {
        let mut remote = mapping::map(ctx.lookup, report.clone(), p.clone(), search)?;
        remote.series = remote.series.take().map(|s| shared.series(s));
        remote.episodes = shared.episodes(std::mem::replace(&mut remote.episodes, Arc::from([])));
        if remote.series.is_none() {
            let matching =
                scene::find_tvdb_id(ctx.lookup, &p.series_title, &p.release_title, p.season_number)?;
            let rejection = match matching {
                Some(tvdb_id) => Rejection::permanent(
                    RejectionReason::MatchesAnotherSeries,
                    format!(
                        "{} matches an alias for series with TVDB ID: {tvdb_id}",
                        p.series_title
                    ),
                ),
                None => Rejection::permanent(RejectionReason::UnknownSeries, "Unknown Series"),
            };
            decision = Some(Decision {
                remote,
                rejections: vec![rejection],
            });
        } else if remote.episodes.is_empty() {
            decision = Some(Decision {
                remote,
                rejections: vec![Rejection::permanent(
                    RejectionReason::UnknownEpisode,
                    "Unable to identify correct episode(s) using release name and scene mappings",
                )],
            });
        } else {
            augment(ctx, &mut remote);
            remote.custom_formats = formats::release_formats(ctx.catalog, &remote, remote.release.size);
            let profile = remote
                .series
                .as_ref()
                .and_then(|s| ctx.catalog.profile(s.quality_profile_id));
            let ids: Vec<i64> = remote.custom_formats.iter().map(|f| f.id).collect();
            remote.custom_format_score = profile
                .map(|p| profile::custom_format_score(p, &ids))
                .unwrap_or(0);
            tracing::trace!(
                score = remote.custom_format_score,
                formats = formats::names(&remote.custom_formats),
                title = report.title,
                "custom format score calculated"
            );
            remote.download_allowed = !remote.episodes.is_empty();
            decision = Some(decision_for(ctx, remote, search));
        }
    }
    if let Some(search) = search {
        if decision.is_none() {
            let parsed = parsed.unwrap_or_else(|| parser::title::ParsedEpisodeInfo {
                languages: parser::language::parse_languages(&report.title),
                quality: parser::quality::parse_quality(&report.title),
                ..Default::default()
            });
            if parsed.series_title.trim().is_empty() {
                let mut remote = RemoteEpisode::new(report);
                remote.languages = parsed.languages.clone();
                remote.parsed = Some(parsed);
                let _ = search;
                return Ok(Some(Decision {
                    remote,
                    rejections: vec![Rejection::permanent(
                        RejectionReason::UnableToParse,
                        "Unable to parse release",
                    )],
                }));
            }
        }
    }
    Ok(decision)
}

/// `RemoteEpisodeAggregationService.Augment`: the languages, as
/// `AggregateLanguages` settles them, and the seed configuration.
fn augment(ctx: &Context<'_>, remote: &mut RemoteEpisode) {
    aggregate_languages(ctx, remote);
    remote.seed_configuration = seed_configuration(ctx, remote);
}

/// `RemoteEpisodeAggregationService.Augment` plus the custom formats: what
/// a release found in a download client (rather than on an indexer) gets
/// filled in before it is shown in the queue.
pub fn augment_tracked(
    catalog: &Catalog,
    lookup: &dyn Lookup,
    now: DateTime<Utc>,
    remote: &mut RemoteEpisode,
    size: i64,
) {
    let ctx = Context { catalog, lookup, now };
    augment(&ctx, remote);
    remote.custom_formats = formats::release_formats(catalog, remote, size);
    remote.custom_format_score = remote
        .series
        .as_ref()
        .and_then(|s| catalog.profile(s.quality_profile_id))
        .map(|p| crate::decision::upgradable::format_score(p, &remote.custom_formats))
        .unwrap_or(0);
}

fn aggregate_languages(ctx: &Context<'_>, remote: &mut RemoteEpisode) {
    use crate::parser::language::lang;
    let parsed = remote.parsed_or_default().into_owned();
    let mut languages = parsed.languages.clone();
    let Some(series) = remote.series.clone() else {
        remote.languages = if !remote.release.languages.is_empty() {
            remote.release.languages.clone()
        } else {
            languages
        };
        return;
    };
    let release_tokens = if parsed.release_tokens.is_empty() {
        parsed.release_title.clone()
    } else {
        parsed.release_tokens.clone()
    };
    if !remote.release.languages.is_empty() {
        languages = remote.release.languages.clone();
    } else {
        let normalized_release_tokens = parser::normalize_episode_title(&release_tokens);
        let mut tokens = release_tokens.clone();
        let mut to_remove: Vec<i64> = Vec::new();
        for episode in remote.episodes.iter() {
            let title = episode.title.clone().unwrap_or_default();
            let episode_languages = parser::language::parse_languages(&title);
            if episode_languages.contains(&lang::UNKNOWN) {
                continue;
            }
            let normalized_title = parser::normalize_episode_title(&title);
            if let Some(index) = normalized_release_tokens
                .to_lowercase()
                .find(&normalized_title.to_lowercase())
            {
                if index + normalized_title.len() <= tokens.len() && tokens.is_char_boundary(index) {
                    let end = (index + normalized_title.len()).min(tokens.len());
                    if tokens.is_char_boundary(end) {
                        tokens.replace_range(index..end, "");
                    }
                }
                to_remove.extend(episode_languages);
            }
        }
        let still_there = parser::language::parse_languages(&tokens);
        to_remove.retain(|l| !still_there.contains(l));
        languages.retain(|l| !to_remove.contains(l));
    }
    if !remote.release.title.trim().is_empty() {
        let indexer = ctx
            .catalog
            .indexer(remote.release.indexer_id)
            .or_else(|| ctx.catalog.indexer_by_name(&remote.release.indexer));
        if let Some(indexer) = indexer {
            if !indexer.multi_languages.is_empty()
                && parser::language::has_multiple_languages(&remote.release.title)
            {
                if languages.is_empty() || (languages.len() == 1 && languages[0] == lang::UNKNOWN) {
                    languages = indexer.multi_languages.clone();
                } else {
                    for l in &indexer.multi_languages {
                        if !languages.contains(l) {
                            languages.push(*l);
                        }
                    }
                }
            }
        }
    }
    if languages.is_empty() || (languages.len() == 1 && languages[0] == lang::UNKNOWN) {
        languages = vec![series.original_language_id];
        tracing::debug!(
            language = series.original_language_id,
            "language couldn't be parsed from release, fallback to series original language"
        );
    }
    if languages.contains(&lang::ORIGINAL) {
        languages.retain(|l| *l != lang::ORIGINAL);
        if !languages.contains(&series.original_language_id) {
            languages.push(series.original_language_id);
        } else {
            languages.push(lang::UNKNOWN);
        }
    }
    remote.languages = languages;
}

/// `SeedConfigProvider.GetSeedConfiguration`.
fn seed_configuration(ctx: &Context<'_>, remote: &RemoteEpisode) -> Option<SeedConfiguration> {
    if remote.release.protocol != Protocol::Torrent || remote.release.indexer_id == 0 {
        return None;
    }
    let indexer = ctx.catalog.indexer(remote.release.indexer_id)?;
    let full_season = remote.parsed.as_ref().is_some_and(|p| p.full_season);
    let seed_time = if full_season {
        indexer.season_pack_seed_time
    } else {
        indexer.seed_time
    };
    Some(SeedConfiguration {
        ratio: indexer.seed_ratio,
        seed_time_minutes: seed_time,
    })
}

/// `GetDecisionForReport`: the specifications by priority, stopping at the
/// first priority that rejects.
fn decision_for(ctx: &Context<'_>, remote: RemoteEpisode, search: Option<&SearchCriteria>) -> Decision {
    let series = remote.series.clone().expect("a decision needs a series");
    let fallback_profile;
    let profile = match ctx.catalog.profile(series.quality_profile_id) {
        Some(p) => p,
        None => {
            fallback_profile = crate::model::QualityProfile {
                id: 0,
                name: String::new(),
                cutoff: 0,
                upgrade_allowed: false,
                items: Vec::new(),
                format_items: Vec::new(),
                min_format_score: 0,
                cutoff_format_score: 0,
                min_upgrade_format_score: 0,
            };
            &fallback_profile
        }
    };
    let subject = Subject {
        remote: &remote,
        series: &series,
        profile,
        search,
    };
    let mut rejections = Vec::new();
    for priority in [Priority::Default, Priority::Disk] {
        for (name, p, spec) in SPECIFICATIONS {
            if *p != priority {
                continue;
            }
            if let Some(rejection) = spec(ctx, &subject) {
                tracing::trace!(spec = name, reason = rejection.message, "specification rejected");
                rejections.push(rejection);
            }
        }
        if !rejections.is_empty() {
            break;
        }
    }
    Decision { remote, rejections }
}

/// `PrioritizeDecisions`: within each series, best first; decisions without
/// a series keep their order at the end.
pub fn prioritize(catalog: &Catalog, now: DateTime<Utc>, decisions: Vec<Decision>) -> Vec<Decision> {
    crate::decision::prioritize::by_group(
        decisions,
        |d| d.remote.series.as_ref().map(|s| s.id),
        |x, y| compare(catalog, now, x, y),
    )
}

type Comparer = fn(&Catalog, DateTime<Utc>, &Decision, &Decision) -> Ordering;

/// `DownloadDecisionComparer.Compare`: greater is better. A total order on
/// the decisions of one series, so sorting with it cannot panic, thanks to
/// one step of Unarr's own (`compare_protocols_still_tied`, see
/// [`crate::decision::prioritize::compare_protocols_still_tied`]).
pub fn compare(catalog: &Catalog, now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let comparers: [Comparer; 10] = [
        compare_quality,
        compare_custom_format_score,
        compare_protocol,
        compare_episode_count,
        compare_episode_number,
        compare_indexer_priority,
        compare_protocols_still_tied,
        compare_peers_if_torrent,
        compare_age_if_usenet,
        compare_size,
    ];
    for c in comparers {
        let result = c(catalog, now, x, y);
        if result != Ordering::Equal {
            return result;
        }
    }
    Ordering::Equal
}

fn quality_index(catalog: &Catalog, d: &Decision) -> usize {
    let series = d.remote.series.as_ref().unwrap();
    let quality = d.remote.parsed_or_default().quality.quality.quality_id;
    catalog
        .profile(series.quality_profile_id)
        .map(|p| profile::index_of(p, quality))
        .unwrap_or(0)
}

fn compare_quality(catalog: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let by_index = quality_index(catalog, x).cmp(&quality_index(catalog, y));
    if catalog.config.download_propers_and_repacks == ProperDownloadTypes::DoNotPrefer {
        return by_index;
    }
    by_index.then_with(|| {
        crate::decision::upgradable::compare_revision(
            &x.remote.parsed_or_default().quality.quality,
            &y.remote.parsed_or_default().quality.quality,
        )
    })
}

fn compare_custom_format_score(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    x.remote.custom_format_score.cmp(&y.remote.custom_format_score)
}

fn compare_protocol(catalog: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let preferred = |d: &Decision| {
        let series = d.remote.series.as_ref().unwrap();
        catalog
            .delay_profile_for(&series.tags)
            .is_some_and(|p| p.preferred_protocol == d.remote.release.protocol)
    };
    preferred(x).cmp(&preferred(y))
}

fn compare_episode_count(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let full = |d: &Decision| d.remote.parsed_or_default().full_season;
    let season_pack = full(x).cmp(&full(y));
    if season_pack != Ordering::Equal {
        return season_pack;
    }
    let anime = |d: &Decision| d.remote.series.as_ref().unwrap().series_type == SeriesType::Anime;
    if anime(x) && anime(y) {
        return x.remote.episodes.len().cmp(&y.remote.episodes.len());
    }
    y.remote.episodes.len().cmp(&x.remote.episodes.len())
}

fn compare_episode_number(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let min = |d: &Decision| {
        d.remote
            .episodes
            .iter()
            .map(|e| e.episode_number)
            .min()
            .unwrap_or(0)
    };
    min(y).cmp(&min(x))
}

fn compare_indexer_priority(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    y.remote
        .release
        .indexer_priority
        .cmp(&x.remote.release.indexer_priority)
}

fn log_bucket(n: Option<i64>) -> i64 {
    match n {
        Some(n) if n > 0 => (n as f64).log10().round() as i64,
        _ => 0,
    }
}

fn compare_protocols_still_tied(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    crate::decision::prioritize::compare_protocols_still_tied(
        x.remote.release.protocol,
        y.remote.release.protocol,
    )
}

fn compare_peers_if_torrent(_c: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    if x.remote.release.protocol != Protocol::Torrent || y.remote.release.protocol != Protocol::Torrent {
        return Ordering::Equal;
    }
    log_bucket(x.remote.release.seeders)
        .cmp(&log_bucket(y.remote.release.seeders))
        .then_with(|| log_bucket(x.remote.release.peers).cmp(&log_bucket(y.remote.release.peers)))
}

fn compare_age_if_usenet(_c: &Catalog, now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    if x.remote.release.protocol != Protocol::Usenet || y.remote.release.protocol != Protocol::Usenet {
        return Ordering::Equal;
    }
    let bucket = |d: &Decision| {
        let hours = specs::release_age_hours(now, &d.remote.release);
        let days = (now - d.remote.release.publish_date).num_days();
        if hours < 1.0 {
            1000
        } else if hours <= 24.0 {
            100
        } else if days <= 7 {
            10
        } else {
            1
        }
    };
    bucket(x).cmp(&bucket(y))
}

/// `long.Round(level)`: down to a multiple of `level`, below zero as well.
fn round_to(value: i64, level: i64) -> i64 {
    value.div_euclid(level) * level
}

fn compare_size(catalog: &Catalog, _now: DateTime<Utc>, x: &Decision, y: &Decision) -> Ordering {
    let key = |d: &Decision| {
        let series = d.remote.series.as_ref().unwrap();
        let quality = d.remote.parsed_or_default().quality.quality.quality_id;
        let preferred = catalog.definition(quality).preferred_size;
        let two_hundred = crate::decision::megabytes(200);
        match preferred {
            Some(preferred) if series.runtime > 0 => {
                let preferred_size = series.runtime * (preferred * 1024.0 * 1024.0).round_ties_even() as i64;
                -round_to(d.remote.release.size - preferred_size, two_hundred).abs()
            }
            _ => round_to(d.remote.release.size, two_hundred),
        }
    };
    key(x).cmp(&key(y))
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;

    use chrono::Duration;

    use super::*;
    use crate::decision::testing::{default_profile, episode, series, MemoryLookup};
    use crate::model::{BlocklistEntry, Episode, EpisodeFile, HistoryEntry, QualityProfile, SceneMapping};

    fn now() -> DateTime<Utc> {
        DateTime::parse_from_rfc3339("2024-03-01T12:00:00Z")
            .unwrap()
            .with_timezone(&Utc)
    }

    fn profile() -> QualityProfile {
        default_profile(&[], 0, true)
    }

    fn catalog() -> Catalog {
        Catalog {
            now: now(),
            profiles: vec![profile()],
            ..Default::default()
        }
    }

    fn library() -> MemoryLookup {
        MemoryLookup {
            series: vec![series(1, "The Show", 1), series(2, "Other Show", 1)],
            episodes: (1..=4)
                .map(|n| episode(n, 1, 1, n))
                .chain((1..=4).map(|n| episode(10 + n, 2, 1, n)))
                .collect(),
            ..Default::default()
        }
    }

    fn release(title: &str) -> ReleaseInfo {
        ReleaseInfo {
            guid: title.into(),
            title: title.into(),
            size: 1024 * 1024 * 1024,
            indexer_id: 1,
            indexer: "Indexer".into(),
            protocol: Protocol::Usenet,
            publish_date: now() - Duration::hours(2),
            ..Default::default()
        }
    }

    fn titles(ds: &[Decision]) -> Vec<String> {
        ds.iter().map(|d| d.remote.release.title.clone()).collect()
    }

    /// A batch of many releases keeps one copy of each series and of each
    /// list of episodes, however many releases point at it, and the
    /// ranking moves the decisions
    /// instead of copying them: a copy apiece is what an RSS sync of 1,100
    /// releases and an interactive search kept in memory.
    #[test]
    fn the_decisions_of_a_batch_share_their_series_and_episodes() {
        let lookup = library();
        let releases: Vec<ReleaseInfo> = [
            "The.Show.S01E01.720p.HDTV.x264-GRP",
            "The.Show.S01E01.1080p.WEB-DL.x264-GRP",
            "Other.Show.S01E02.720p.HDTV.x264-GRP",
            "The.Show.S01E02.1080p.BluRay.x264-GRP",
            "Unknown.Thing.S01E01.720p.HDTV.x264-GRP",
            "Other.Show.S01E03.1080p.WEB-DL.x264-GRP",
        ]
        .iter()
        .map(|t| release(t))
        .collect();
        let decisions = decide(&catalog(), &lookup, now(), releases, DecisionInput::Rss);
        let of = |id: i64| -> Vec<&Arc<Series>> {
            decisions
                .iter()
                .filter_map(|d| d.remote.series.as_ref())
                .filter(|s| s.id == id)
                .collect()
        };
        let (one, two) = (of(1), of(2));
        assert_eq!((one.len(), two.len()), (3, 2));
        assert!(one.iter().all(|s| Arc::ptr_eq(s, one[0])));
        assert!(two.iter().all(|s| Arc::ptr_eq(s, two[0])));
        let (one, two) = (Arc::clone(one[0]), Arc::clone(two[0]));
        // The decisions and this test's handle, nothing else.
        assert_eq!(Arc::strong_count(&one), 3 + 1);
        assert_eq!(Arc::strong_count(&two), 2 + 1);
        // The two releases of S01E01 share one list of episodes, the
        // others have their own.
        let e01 = Arc::clone(&decisions[0].remote.episodes);
        assert_eq!(e01.iter().map(|e| e.id).collect::<Vec<_>>(), [1]);
        assert!(Arc::ptr_eq(&decisions[1].remote.episodes, &e01));
        assert!(!Arc::ptr_eq(&decisions[3].remote.episodes, &e01));
        assert_eq!(Arc::strong_count(&e01), 2 + 1);

        let buffers = |ds: &[Decision]| {
            let mut b: Vec<_> = ds.iter().map(|d| d.remote.release.title.as_ptr()).collect();
            b.sort();
            b
        };
        let before = buffers(&decisions);
        let ranked = prioritize(&catalog(), now(), decisions);
        assert_eq!(buffers(&ranked), before, "prioritize copied the decisions");
        assert_eq!(Arc::strong_count(&one), 3 + 1);
        assert_eq!(Arc::strong_count(&two), 2 + 1);
        assert_eq!(Arc::strong_count(&e01), 2 + 1);
        assert_eq!(
            titles(&ranked),
            [
                "The.Show.S01E02.1080p.BluRay.x264-GRP",
                "The.Show.S01E01.1080p.WEB-DL.x264-GRP",
                "The.Show.S01E01.720p.HDTV.x264-GRP",
                "Other.Show.S01E03.1080p.WEB-DL.x264-GRP",
                "Other.Show.S01E02.720p.HDTV.x264-GRP",
                "Unknown.Thing.S01E01.720p.HDTV.x264-GRP",
            ]
        );
    }

    /// The library, its series' runtime one minute longer at each lookup
    /// by title, and its episodes' runtime at each lookup by number: a
    /// series and an episode that change between two releases of a batch.
    struct Changing {
        library: MemoryLookup,
        lookups: Cell<i64>,
    }

    impl Lookup for Changing {
        fn series_by_id(&self, id: i64) -> Option<Series> {
            self.library.series_by_id(id)
        }
        fn series_by_clean_title(&self, clean_title: &str) -> Vec<Series> {
            self.lookups.set(self.lookups.get() + 1);
            let mut found = self.library.series_by_clean_title(clean_title);
            for s in &mut found {
                s.runtime += self.lookups.get();
            }
            found
        }
        fn series_by_clean_title_and_year(&self, clean_title: &str, year: i64) -> Vec<Series> {
            self.library.series_by_clean_title_and_year(clean_title, year)
        }
        fn series_inexact(&self, clean_title: &str) -> Vec<Series> {
            self.library.series_inexact(clean_title)
        }
        fn series_by_tvdb_id(&self, tvdb_id: i64) -> Option<Series> {
            self.library.series_by_tvdb_id(tvdb_id)
        }
        fn series_by_tv_rage_id(&self, tv_rage_id: i64) -> Option<Series> {
            self.library.series_by_tv_rage_id(tv_rage_id)
        }
        fn series_by_imdb_id(&self, imdb_id: &str) -> Option<Series> {
            self.library.series_by_imdb_id(imdb_id)
        }
        fn episodes_by_season(&self, series_id: i64, season: i64) -> Vec<Episode> {
            self.library.episodes_by_season(series_id, season)
        }
        fn episodes_by_scene_season(&self, series_id: i64, scene_season: i64) -> Vec<Episode> {
            self.library.episodes_by_scene_season(series_id, scene_season)
        }
        fn episode_by_number(&self, series_id: i64, season: i64, number: i64) -> Option<Episode> {
            let mut found = self.library.episode_by_number(series_id, season, number)?;
            found.runtime += self.lookups.get();
            Some(found)
        }
        fn episode_by_absolute(&self, series_id: i64, absolute: i64) -> Option<Episode> {
            self.library.episode_by_absolute(series_id, absolute)
        }
        fn episodes_by_scene_numbering(
            &self,
            series_id: i64,
            scene_season: i64,
            scene_episode: i64,
        ) -> Vec<Episode> {
            self.library
                .episodes_by_scene_numbering(series_id, scene_season, scene_episode)
        }
        fn episodes_by_scene_absolute(&self, series_id: i64, scene_absolute: i64) -> Vec<Episode> {
            self.library.episodes_by_scene_absolute(series_id, scene_absolute)
        }
        fn episodes_by_air_date(&self, series_id: i64, air_date: &str) -> Vec<Episode> {
            self.library.episodes_by_air_date(series_id, air_date)
        }
        fn episodes_by_file(&self, file_id: i64) -> Vec<Episode> {
            self.library.episodes_by_file(file_id)
        }
        fn episode_file(&self, id: i64) -> Option<EpisodeFile> {
            self.library.episode_file(id)
        }
        fn scene_mappings_by_parse_term(&self, parse_term: &str) -> Vec<SceneMapping> {
            self.library.scene_mappings_by_parse_term(parse_term)
        }
        fn history_for_episode(&self, episode_id: i64) -> Vec<HistoryEntry> {
            self.library.history_for_episode(episode_id)
        }
        fn blocklist_for_series(&self, series_id: i64) -> std::sync::Arc<[BlocklistEntry]> {
            self.library.blocklist_for_series(series_id)
        }
        fn free_space(&self, path: &str) -> Option<i64> {
            self.library.free_space(path)
        }
        fn file_exists(&self, path: &str) -> bool {
            self.library.file_exists(path)
        }
    }

    /// A series or an episode that changes between two releases of one
    /// batch is not shared: the later release is judged against it as it
    /// is then.
    #[test]
    fn a_series_that_changes_during_a_batch_is_not_shared() {
        let lookup = Changing {
            library: library(),
            lookups: Cell::new(0),
        };
        let base = lookup.library.series[0].runtime;
        let releases = vec![
            release("The.Show.S01E01.1080p.BluRay.x264-GRP"),
            release("The.Show.S01E01.720p.HDTV.x264-GRP"),
        ];
        let decisions = decide(&catalog(), &lookup, now(), releases, DecisionInput::Rss);
        let (first, second) = (
            decisions[0].remote.series.as_ref().expect("mapped"),
            decisions[1].remote.series.as_ref().expect("mapped"),
        );
        assert!(!Arc::ptr_eq(first, second));
        assert_eq!(first.runtime, base + 1);
        assert_eq!(second.runtime, base + 2);
        let (first, second) = (&decisions[0].remote.episodes, &decisions[1].remote.episodes);
        assert!(!Arc::ptr_eq(first, second));
        assert_eq!((first[0].id, second[0].id), (1, 1));
        assert_eq!((first[0].runtime, second[0].runtime), (1, 2));
    }

    /// `prioritize()` orders as the code first ported did, series by
    /// series, on batches of torrents and usenet releases for several
    /// series where no delay profile applies.
    #[test]
    fn prioritize_sorts_each_series_on_its_own() {
        fn old(catalog: &Catalog, now: DateTime<Utc>, decisions: Vec<Decision>) -> Vec<Decision> {
            let mut with_series: Vec<Decision> = Vec::new();
            let mut without: Vec<Decision> = Vec::new();
            for d in decisions {
                if d.remote.series.is_some() {
                    with_series.push(d);
                } else {
                    without.push(d);
                }
            }
            let mut order: Vec<i64> = Vec::new();
            for d in &with_series {
                let id = d.remote.series.as_ref().unwrap().id;
                if !order.contains(&id) {
                    order.push(id);
                }
            }
            let mut out = Vec::new();
            for id in order {
                let mut group: Vec<Decision> = with_series
                    .iter()
                    .filter(|d| d.remote.series.as_ref().unwrap().id == id)
                    .cloned()
                    .collect();
                group.sort_by(|a, b| compare(catalog, now, b, a));
                out.extend(group);
            }
            out.extend(without);
            out
        }
        let catalog = catalog();
        let all: Vec<Arc<Series>> = (1..=3).map(|i| Arc::new(series(i, "S", 1))).collect();
        let mut seed: u64 = 42;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let (mut same, mut diff, mut panics, mut mismatched_panic) = (0, 0, 0, 0);
        for _ in 0..300 {
            let n = 20 + rnd(20) as usize;
            let ds: Vec<Decision> = (0..n)
                .map(|i| {
                    let mut r = RemoteEpisode::new(release(&format!("r{i}")));
                    r.series = (rnd(10) != 0).then(|| all[rnd(3) as usize].clone());
                    r.episodes = vec![episode(1 + rnd(3) as i64, 1, 1, 1 + rnd(3) as i64)].into();
                    if rnd(2) == 0 {
                        r.release.protocol = Protocol::Torrent;
                        r.release.seeders = Some(10i64.pow(rnd(4) as u32));
                        r.release.peers = Some(10i64.pow(rnd(3) as u32));
                    }
                    r.release.publish_date = now() - Duration::hours(rnd(24 * 30) as i64);
                    r.release.size = (1 + rnd(5) as i64) * 1024 * 1024 * 1024;
                    Decision {
                        remote: r,
                        rejections: Vec::new(),
                    }
                })
                .collect();
            let a =
                std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| old(&catalog, now(), ds.clone())));
            let b = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                prioritize(&catalog, now(), ds.clone())
            }));
            match (a, b) {
                (Ok(a), Ok(b)) if titles(&a) == titles(&b) => same += 1,
                (Ok(_), Ok(_)) => diff += 1,
                (Err(_), Err(_)) => panics += 1,
                _ => mismatched_panic += 1,
            }
        }
        assert!(same > 0);
        assert_eq!((diff, mismatched_panic), (0, 0), "{panics} panics alike");
    }

    fn delay_profile(preferred: Protocol) -> crate::model::DelayProfile {
        crate::model::DelayProfile {
            id: 1,
            enable_usenet: true,
            enable_torrent: true,
            preferred_protocol: preferred,
            usenet_delay: 0,
            torrent_delay: 0,
            order: i64::from(i32::MAX),
            tags: Vec::new(),
            bypass_if_highest_quality: false,
            bypass_if_above_custom_format_score: false,
            minimum_custom_format_score: 0,
        }
    }

    /// The cycle that made the sort panic when no delay profile prefers a
    /// protocol (here none at all): torrent A
    /// (1,000 seeders, 1 GB) beat torrent B (10 seeders, 3 GB) on seeders,
    /// B beat usenet C (2 GB) on size and C beat A on size. Now a torrent
    /// and a usenet release still tied before the seeders are ordered
    /// usenet first; the torrents keep their order.
    #[test]
    fn a_torrent_and_a_usenet_release_tied_rank_usenet_first() {
        let catalog = catalog();
        let show = Arc::new(series(1, "The Show", 1));
        let make = |title: &str, torrent: Option<i64>, gigabytes: i64| {
            let mut r = RemoteEpisode::new(release(title));
            r.series = Some(show.clone());
            r.episodes = vec![episode(1, 1, 1, 1)].into();
            r.release.size = gigabytes * 1024 * 1024 * 1024;
            if let Some(seeders) = torrent {
                r.release.protocol = Protocol::Torrent;
                r.release.seeders = Some(seeders);
            }
            Decision {
                remote: r,
                rejections: Vec::new(),
            }
        };
        let ranked = prioritize(
            &catalog,
            now(),
            vec![
                make("A", Some(1000), 1),
                make("B", Some(10), 3),
                make("C", None, 2),
            ],
        );
        assert_eq!(titles(&ranked), ["C", "A", "B"]);
    }

    /// Sizes rank in steps of 200 MB that `long.Round` counts down, below the
    /// preferred size as well: 590 MB is a step away from 600 MB, 610 MB is
    /// not.
    #[test]
    fn sizes_rank_in_steps_counted_down() {
        let mut catalog = catalog();
        let mut show = series(1, "The Show", 1);
        show.runtime = 60;
        let show = Arc::new(show);
        let ranked = |catalog: &Catalog, sizes: &[i64]| -> Vec<i64> {
            let decisions = sizes
                .iter()
                .map(|megabytes| {
                    let mut r = RemoteEpisode::new(release("A"));
                    r.series = Some(show.clone());
                    r.episodes = vec![episode(1, 1, 1, 1)].into();
                    r.release.size = megabytes * 1024 * 1024;
                    Decision {
                        remote: r,
                        rejections: Vec::new(),
                    }
                })
                .collect();
            prioritize(catalog, now(), decisions)
                .iter()
                .map(|d| d.remote.release.size / 1024 / 1024)
                .collect()
        };
        let definition = |preferred_size| crate::model::QualityDefinition {
            preferred_size,
            ..catalog.definition(0)
        };
        let (unlimited, preferred) = (definition(None), definition(Some(10.0)));
        catalog.definitions = vec![unlimited];
        assert_eq!(ranked(&catalog, &[90, 110]), [90, 110]);
        assert_eq!(ranked(&catalog, &[190, 210]), [210, 190]);
        catalog.definitions = vec![preferred];
        assert_eq!(ranked(&catalog, &[590, 610, 790, 810]), [610, 790, 590, 810]);
    }

    /// The rejections of a release read in the order the original evaluates
    /// its specifications, those of its `Search` folder last.
    #[test]
    fn rejections_come_in_the_originals_order() {
        let mut lookup = library();
        lookup.episodes[1].episode_file_id = 7;
        lookup.files = vec![EpisodeFile {
            id: 7,
            series_id: 1,
            season_number: 1,
            relative_path: "Season 01/The Show - S01E02.mkv".into(),
            original_file_path: None,
            size: 1024 * 1024 * 1024,
            date_added: now() - Duration::days(30),
            scene_name: None,
            release_group: None,
            release_hash: None,
            quality: crate::model::QualityModel {
                quality_id: 7,
                version: 1,
                real: 0,
                is_repack: false,
            },
            languages: vec![1],
            media_info: None,
            indexer_flags: 0,
            release_type: crate::model::ReleaseType::SingleEpisode,
        }];
        let search = SearchCriteria {
            series: lookup.series[0].clone(),
            episodes: vec![lookup.episodes[0].clone()],
            kind: crate::decision::SearchKind::SingleEpisode {
                season_number: 1,
                episode_number: 1,
            },
            monitored_episodes_only: false,
            user_invoked_search: true,
            interactive_search: true,
        };
        let decisions = decide(
            &catalog(),
            &lookup,
            now(),
            vec![release("The.Show.S01E02.720p.HDTV.x264-GRP")],
            DecisionInput::Search(&search),
        );
        let messages: Vec<&str> = decisions[0]
            .rejections
            .iter()
            .map(|r| r.message.as_str())
            .collect();
        assert_eq!(
            messages,
            [
                "Existing file meets cutoff: Unknown",
                "Episode wasn't requested: 1x2",
                "Wrong episode"
            ]
        );
    }

    /// `compare` is a total order on the decisions of one series, on random
    /// batches of torrents and usenet releases, with no delay profile and
    /// with one preferring either protocol or neither (`Unknown`), with
    /// some releases of unknown protocol, for anime and other series: the
    /// sort never panics.
    #[test]
    fn compare_is_a_total_order_within_a_series() {
        use crate::decision::prioritize::{assert_total_order, Rng};
        let mut rng = Rng(7);
        for round in 0..400 {
            let mut catalog = catalog();
            catalog.delay_profiles = match round % 4 {
                0 => Vec::new(),
                1 => vec![delay_profile(Protocol::Usenet)],
                2 => vec![delay_profile(Protocol::Torrent)],
                _ => vec![delay_profile(Protocol::Unknown)],
            };
            let mut show = series(1, "The Show", 1);
            if rng.below(2) == 0 {
                show.series_type = SeriesType::Anime;
            }
            let show = Arc::new(show);
            let n = 5 + rng.below(20) as usize;
            let ds: Vec<Decision> = (0..n)
                .map(|i| {
                    let mut r = RemoteEpisode::new(release(&format!("r{i}")));
                    r.series = Some(show.clone());
                    let first = 1 + rng.below(3) as i64;
                    let count = 1 + rng.below(2) as i64;
                    r.episodes = (first..first + count).map(|e| episode(e, 1, 1, e)).collect();
                    r.custom_format_score = rng.below(2) as i64 * 10;
                    r.release.indexer_priority = 25 * (1 + rng.below(2) as i64);
                    match rng.below(9) {
                        0..=3 => {
                            r.release.protocol = Protocol::Torrent;
                            r.release.seeders = Some(10i64.pow(rng.below(4) as u32));
                            r.release.peers = Some(10i64.pow(rng.below(3) as u32));
                        }
                        4 => r.release.protocol = Protocol::Unknown,
                        _ => {}
                    }
                    r.release.publish_date = now() - Duration::minutes(rng.below(60 * 24 * 30) as i64);
                    r.release.size = (1 + rng.below(5) as i64) * 1024 * 1024 * 1024;
                    Decision {
                        remote: r,
                        rejections: Vec::new(),
                    }
                })
                .collect();
            assert_total_order(
                &ds,
                |x, y| compare(&catalog, now(), x, y),
                |d| format!("{:?}", d.remote.release),
            );
            prioritize(&catalog, now(), ds);
        }
    }
}
