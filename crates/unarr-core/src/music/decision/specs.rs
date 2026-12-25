//! Lidarr's `IDecisionEngineSpecification`s, in the order the original
//! runs them: by priority (`Default`, `Parsing` and `Database` are one
//! group, `Disk` the next, run only when the first rejected nothing), and
//! within a group as its source files are compiled, a folder's own files
//! before its subfolders' (`RssSync`, then `Search`).

use crate::decision::lookup::ProperDownloadTypes;
use crate::decision::{megabytes, size_suffix};
use crate::model::{Protocol, QualityModel, QualityProfile};
use crate::music::decision::engine::MusicCatalog;
use crate::music::decision::mapping::{match_album, FUZZY_MATCH_MAX_YEAR_DIFF};
use crate::music::decision::{history_event, MusicLookup, MusicRejection, MusicSearch, RemoteAlbum};
use crate::music::parser::clean_artist_name;

/// What one specification reads.
pub struct Context<'a> {
    pub catalog: &'a MusicCatalog,
    pub lookup: &'a dyn MusicLookup,
    pub remote: &'a RemoteAlbum,
    pub search: Option<&'a MusicSearch>,
    pub profile: &'a QualityProfile,
}

type Spec = fn(&Context) -> anyhow::Result<Option<MusicRejection>>;

/// `(priority, specification)` in the original's order.
pub const SPECIFICATIONS: &[(u8, Spec)] = &[
    (0, acceptable_size),
    (0, already_imported),
    (0, blocked_indexer),
    (0, blocklist),
    (0, custom_format_allowed),
    (0, cutoff),
    (0, discography),
    (0, early_release),
    (1, free_space),
    (0, maximum_size),
    (0, minimum_age),
    (0, not_sample),
    (0, protocol),
    (0, quality_allowed),
    (0, queue),
    (0, raw_disk),
    (0, release_restrictions),
    (0, repack),
    (0, retention),
    (0, torrent_seeding),
    (0, upgrade_allowed),
    (0, upgrade_disk),
    (0, year_match),
    // The original's `Search` and `RssSync` folders, after the rest.
    (0, album_requested),
    (0, artist),
    (0, single_album_search_match),
    (0, delay),
    (1, deleted_track_file),
    (0, history),
    (0, indexer_tag),
    (0, monitored_album),
    (0, proper),
];

fn reject(message: impl Into<String>) -> anyhow::Result<Option<MusicRejection>> {
    Ok(Some(MusicRejection::permanent(message)))
}

fn reject_temporarily(message: impl Into<String>) -> anyhow::Result<Option<MusicRejection>> {
    Ok(Some(MusicRejection::temporary(message)))
}

fn accept() -> anyhow::Result<Option<MusicRejection>> {
    Ok(None)
}

/// `Quality.ToString()`: its name.
pub fn quality_name(id: i64) -> &'static str {
    crate::music::quality::by_id(id).name
}

/// `QualityModel.ToString()`: `"{name} v{version}[ Real:{real}]"`.
pub fn quality_model_string(q: &QualityModel) -> String {
    let mut s = format!("{} v{}", quality_name(q.quality_id), q.version);
    if q.real > 0 {
        s.push_str(&format!(" Real:{}", q.real));
    }
    s
}

/// `ConcatToString` of qualities: joined by `, `.
fn qualities_string(qualities: &[QualityModel]) -> String {
    qualities
        .iter()
        .map(quality_model_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// `QualityProfileQualityItem.ToString()`.
fn profile_item_string(item: &crate::model::ProfileItem) -> String {
    let names: Vec<&str> = crate::profile::qualities_of(item)
        .into_iter()
        .map(quality_name)
        .collect();
    match item.name.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(name) => format!("{name} ({})", names.join(", ")),
        None => names.join(", "),
    }
}

/// `1 kilobit` as Lidarr's `Kilobits()` counts it: 128 bytes.
fn kilobits(n: f64) -> i64 {
    (n * 128.0).round() as i64
}

fn current_qualities(files: &[crate::music::decision::FileFacts]) -> Vec<QualityModel> {
    let mut out: Vec<QualityModel> = Vec::new();
    for f in files {
        if !out.contains(&f.quality) {
            out.push(f.quality);
        }
    }
    out
}

// --- Lidarr's `UpgradableSpecification`, over lists of qualities.

#[derive(PartialEq)]
enum Comparison {
    Downgrade,
    Equal,
    Upgrade,
}

fn compare_model(profile: &QualityProfile, new: &QualityModel, current: &QualityModel) -> i32 {
    let a = crate::profile::index_of(profile, new.quality_id);
    let b = crate::profile::index_of(profile, current.quality_id);
    match a
        .cmp(&b)
        .then(new.real.cmp(&current.real))
        .then(new.version.cmp(&current.version))
    {
        std::cmp::Ordering::Less => -1,
        std::cmp::Ordering::Equal => 0,
        std::cmp::Ordering::Greater => 1,
    }
}

fn is_quality_upgradable(
    catalog: &MusicCatalog,
    profile: &QualityProfile,
    current: &[QualityModel],
    new: &QualityModel,
) -> Comparison {
    let mut total = 0;
    for q in current {
        let c = compare_model(profile, new, q);
        total += c;
        if c < 0 {
            return Comparison::Downgrade;
        }
    }
    if total == 0 {
        return Comparison::Equal;
    }
    if catalog.base.config.download_propers_and_repacks == ProperDownloadTypes::DoNotPrefer {
        let min = current
            .iter()
            .min_by(|a, b| a.real.cmp(&b.real).then(a.version.cmp(&b.version)));
        if let Some(min) = min {
            if new.real.cmp(&min.real).then(new.version.cmp(&min.version)) == std::cmp::Ordering::Greater {
                return Comparison::Equal;
            }
        }
    }
    Comparison::Upgrade
}

/// `IsUpgradable`; the custom formats' scores are both zero, Lidarr's
/// custom formats being outside this port.
pub fn is_upgradable(
    catalog: &MusicCatalog,
    profile: &QualityProfile,
    current: &[QualityModel],
    new: &QualityModel,
) -> bool {
    is_quality_upgradable(catalog, profile, current, new) == Comparison::Upgrade
}

pub fn is_revision_upgrade(current: &QualityModel, new: &QualityModel) -> bool {
    current.quality_id == new.quality_id
        && new
            .real
            .cmp(&current.real)
            .then(new.version.cmp(&current.version))
            == std::cmp::Ordering::Greater
}

fn quality_cutoff_not_met(
    profile: &QualityProfile,
    current: &QualityModel,
    new: Option<&QualityModel>,
) -> bool {
    let cutoff = crate::profile::effective_cutoff(profile);
    if crate::profile::index_of(profile, current.quality_id) < crate::profile::index_of(profile, cutoff) {
        return true;
    }
    new.is_some_and(|n| is_revision_upgrade(current, n))
}

/// `CutoffNotMet`.
pub fn cutoff_not_met(
    profile: &QualityProfile,
    current: &[QualityModel],
    new: Option<&QualityModel>,
) -> bool {
    current.iter().any(|q| quality_cutoff_not_met(profile, q, new)) || profile.cutoff_format_score > 0
}

fn is_upgrade_allowed(
    catalog: &MusicCatalog,
    profile: &QualityProfile,
    current: &[QualityModel],
    new: &QualityModel,
) -> bool {
    let upgrade = is_quality_upgradable(catalog, profile, current, new) == Comparison::Upgrade;
    !upgrade || profile.upgrade_allowed
}

fn cutoff_string(profile: &QualityProfile) -> String {
    let index = crate::profile::index_of(profile, profile.cutoff);
    profile
        .items
        .get(index)
        .map(profile_item_string)
        .unwrap_or_default()
}

// --- The specifications.

fn acceptable_size(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.size == 0 {
        return accept();
    }
    let definition = cx.catalog.base.definition(cx.remote.quality().quality_id);
    let min_duration: i64 = cx.remote.albums.iter().map(|a| a.min_duration()).sum::<i64>() / 1000;
    let max_duration: i64 = cx.remote.albums.iter().map(|a| a.max_duration()).sum::<i64>() / 1000;
    if let Some(min) = definition.min_size {
        if max_duration == 0 {
            return reject("Album duration is 0, unable to validate size until it is available");
        }
        let min_size = kilobits(min) * min_duration;
        if release.size < min_size {
            return reject(format!(
                "{} is smaller than minimum allowed {}",
                size_suffix(release.size),
                size_suffix(min_size)
            ));
        }
    }
    match definition.max_size {
        None => {}
        Some(0.0) => {}
        Some(_) if max_duration == 0 => {
            return reject("Album duration is 0, unable to validate size until it is available")
        }
        Some(max) => {
            let max_size = kilobits(max) * max_duration;
            if release.size > max_size {
                return reject(format!(
                    "{} is larger than maximum allowed {}",
                    size_suffix(release.size),
                    size_suffix(max_size)
                ));
            }
        }
    }
    accept()
}

fn already_imported(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if !cx.catalog.base.config.enable_completed_download_handling {
        return accept();
    }
    let release = &cx.remote.release;
    for album in cx.remote.albums.iter() {
        if cx.lookup.track_files(album.album.id)?.is_empty() {
            continue;
        }
        let history = cx.lookup.history(album.album.id)?;
        let Some(grabbed) = history.iter().find(|h| h.event_type == history_event::GRABBED) else {
            continue;
        };
        let Some(imported) = history.iter().find(|h| {
            h.event_type == history_event::DOWNLOAD_IMPORTED && h.download_id == grabbed.download_id
        }) else {
            continue;
        };
        if grabbed.quality == imported.quality {
            continue;
        }
        if release.protocol == Protocol::Torrent {
            if let Some(hash) = release.info_hash.as_deref() {
                if grabbed.download_id.as_deref() == Some(hash.to_uppercase().as_str()) {
                    return reject("Has same torrent hash as a grabbed and imported release");
                }
            }
        }
        if release.title.to_lowercase() == grabbed.source_title.to_lowercase() {
            return reject("Has same release name as a grabbed and imported release");
        }
    }
    accept()
}

fn blocked_indexer(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    match cx.catalog.base.blocked_indexers.get(&release.indexer_id) {
        Some(status) => reject_temporarily(format!(
            "Indexer {} is blocked till {} due to failures, cannot grab release.",
            release.indexer,
            status
                .disabled_till
                .map(|t| t.format("%m/%d/%Y %H:%M:%S").to_string())
                .unwrap_or_default()
        )),
        None => accept(),
    }
}

fn blocklist(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let release = &cx.remote.release;
    let rows = cx.lookup.blocklist(artist.id)?;
    let blocked = match release.protocol {
        Protocol::Usenet => rows
            .iter()
            .filter(|b| {
                b.source_title
                    .to_lowercase()
                    .contains(&release.title.to_lowercase())
                    && b.protocol == Protocol::Usenet
            })
            .any(|b| {
                if b.published_date == Some(release.publish_date) {
                    return true;
                }
                let same_indexer = b
                    .indexer
                    .as_deref()
                    .is_none_or(|i| i.trim().is_empty() || i.eq_ignore_ascii_case(&release.indexer));
                let same_date = b.published_date.is_none_or(|d| {
                    d - chrono::Duration::minutes(2) <= release.publish_date
                        && d + chrono::Duration::minutes(2) >= release.publish_date
                });
                let same_size = b.size.is_none_or(|s| (s - release.size).abs() <= megabytes(2));
                !same_indexer && same_date && same_size
            }),
        Protocol::Torrent => match release.info_hash.as_deref().filter(|h| !h.trim().is_empty()) {
            Some(hash) => rows.iter().any(|b| {
                b.torrent_info_hash
                    .as_deref()
                    .is_some_and(|h| h.eq_ignore_ascii_case(hash))
            }),
            None => rows.iter().any(|b| {
                b.source_title
                    .to_lowercase()
                    .contains(&release.title.to_lowercase())
                    && b.protocol == Protocol::Torrent
                    && b.indexer
                        .as_deref()
                        .is_some_and(|i| i.eq_ignore_ascii_case(&release.indexer))
            }),
        },
        Protocol::Unknown => false,
    };
    if blocked {
        return reject("Release is blocklisted");
    }
    accept()
}

fn custom_format_allowed(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let min = cx.profile.min_format_score;
    let score = cx.remote.custom_format_score;
    if score < min {
        return reject(format!(
            "Custom Formats  have score {score} below Artist profile minimum {min}"
        ));
    }
    accept()
}

fn cutoff(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let new = cx.remote.quality();
    for album in cx.remote.albums.iter() {
        let missing = cx.lookup.tracks_missing(album.album.id)?;
        let files = cx.lookup.track_files(album.album.id)?;
        if !missing && !files.is_empty() {
            let current = current_qualities(&files);
            if !cutoff_not_met(cx.profile, &current, Some(&new)) {
                return reject(format!(
                    "Existing files meets cutoff: {}",
                    cutoff_string(cx.profile)
                ));
            }
        }
    }
    accept()
}

fn discography(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if cx.remote.parsed.as_ref().is_some_and(|p| p.discography) {
        let limit = cx.catalog.base.now + chrono::Duration::hours(24);
        let unreleased = cx.remote.albums.iter().any(|a| {
            a.album
                .release_date
                .as_deref()
                .and_then(crate::music::decision::parse_date)
                .is_none_or(|d| d > limit)
        });
        if unreleased {
            return reject("Discography release rejected. All albums haven't released yet.");
        }
    }
    accept()
}

fn early_release(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.indexer_id == 0 || cx.remote.albums.len() != 1 {
        return accept();
    }
    let Some(limit) = cx.catalog.early_release_limits.get(&release.indexer_id).copied() else {
        return accept();
    };
    let Some(date) = cx.remote.albums[0]
        .album
        .release_date
        .as_deref()
        .and_then(crate::music::decision::parse_date)
    else {
        return accept();
    };
    if date > release.publish_date + chrono::Duration::days(limit) {
        return reject(format!(
            "Release published date, {}, is outside of {limit} day early grab limit allowed by user",
            release.publish_date.format("%-m/%-d/%Y")
        ));
    }
    accept()
}

fn free_space(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if cx.catalog.base.config.skip_free_space_check_when_importing {
        return accept();
    }
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let Some(free) = crate::fs::free_space(std::path::Path::new(&artist.path)) else {
        return accept();
    };
    let minimum = megabytes(cx.catalog.base.config.minimum_free_space_when_importing_mb);
    let remaining = free - cx.remote.release.size;
    if remaining <= 0 {
        return reject("Importing after download will exceed available disk space");
    }
    if remaining < minimum {
        return reject(format!(
            "Not enough free space ({}) to import after download: {}. (Settings: Media Management: Minimum Free Space)",
            size_suffix(minimum),
            size_suffix(remaining)
        ));
    }
    accept()
}

fn maximum_size(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let size = cx.remote.release.size;
    let maximum = megabytes(cx.catalog.base.config.indexer.maximum_size);
    if maximum == 0 || size == 0 {
        return accept();
    }
    if size > maximum {
        return reject(format!(
            "{} is too big, maximum size is {} (Settings->Indexers->Maximum Size)",
            size_suffix(size),
            size_suffix(maximum)
        ));
    }
    accept()
}

fn minimum_age(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.protocol != Protocol::Usenet {
        return accept();
    }
    let minimum = cx.catalog.base.config.indexer.minimum_age;
    if minimum == 0 {
        return accept();
    }
    let age = (cx.catalog.base.now - release.publish_date).num_milliseconds() as f64 / 60_000.0;
    if age < minimum as f64 {
        return reject_temporarily(format!(
            "Only {} minutes old, minimum age is {minimum} minutes",
            crate::downloads::grab::format_double((age * 10.0).round() / 10.0)
        ));
    }
    accept()
}

fn not_sample(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.title.to_lowercase().contains("sample") && release.size < megabytes(20) {
        return reject("Sample");
    }
    accept()
}

fn protocol(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let profile = cx.catalog.delay_profile_for(&artist.tags);
    let p = cx.remote.release.protocol;
    if !profile.is_allowed(p) {
        return reject(format!(
            "{} is not enabled for this artist",
            crate::music::decision::protocol_name(p)
        ));
    }
    accept()
}

fn quality_allowed(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let quality = cx.remote.quality().quality_id;
    let index = crate::profile::index_of(cx.profile, quality);
    let allowed = cx.profile.items.get(index).is_some_and(|i| i.allowed);
    if !allowed {
        return reject(format!("{} is not wanted in profile", quality_name(quality)));
    }
    accept()
}

fn queue(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let ids = cx.remote.album_ids();
    let new = cx.remote.quality();
    for queued in cx
        .catalog
        .queue
        .iter()
        .filter(|q| q.artist_id == artist.id && q.album_ids.iter().any(|a| ids.contains(a)))
    {
        if queued.failed_pending {
            continue;
        }
        let current = [queued.quality];
        if !cutoff_not_met(cx.profile, &current, Some(&new)) {
            return reject(format!(
                "Release in queue already meets cutoff: {}",
                quality_model_string(&queued.quality)
            ));
        }
        if !is_upgradable(cx.catalog, cx.profile, &current, &new) {
            return reject(format!(
                "Release in queue is of equal or higher preference: {}",
                quality_model_string(&queued.quality)
            ));
        }
        if !is_upgrade_allowed(cx.catalog, cx.profile, &current, &new) {
            return reject("Another release is queued and the Quality profile does not allow upgrades");
        }
        if is_revision_upgrade(&queued.quality, &new)
            && cx.catalog.base.config.download_propers_and_repacks == ProperDownloadTypes::DoNotUpgrade
        {
            return reject("Proper downloading is disabled");
        }
    }
    accept()
}

fn raw_disk(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let container = cx.remote.release.container.as_deref().unwrap_or("");
    if ["vob", "iso"].contains(&container.to_lowercase().as_str()) {
        return reject("Raw CD release");
    }
    accept()
}

fn release_restrictions(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let release = &cx.remote.release;
    let profiles = cx
        .catalog
        .base
        .release_profiles_for(&artist.tags, release.indexer_id);
    for p in profiles.iter().filter(|p| !p.required.is_empty()) {
        if !p
            .required
            .iter()
            .any(|t| crate::decision::specs::term_matches(t, &release.title))
        {
            return reject(format!(
                "Does not contain one of the required terms: {}",
                p.required.join(", ")
            ));
        }
    }
    for p in profiles.iter().filter(|p| !p.ignored.is_empty()) {
        let found: Vec<&String> = p
            .ignored
            .iter()
            .filter(|t| crate::decision::specs::term_matches(t, &release.title))
            .collect();
        if !found.is_empty() {
            return reject(format!(
                "Contains these ignored terms: {}",
                found.iter().map(|s| s.as_str()).collect::<Vec<_>>().join(", ")
            ));
        }
    }
    accept()
}

fn repack(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let new = cx.remote.quality();
    if !new.is_repack {
        return accept();
    }
    let propers = cx.catalog.base.config.download_propers_and_repacks;
    if propers == ProperDownloadTypes::DoNotPrefer {
        return accept();
    }
    let group = cx.remote.parsed.as_ref().and_then(|p| p.release_group.clone());
    for album in cx.remote.albums.iter() {
        for file in cx.lookup.track_files(album.album.id)? {
            if !is_revision_upgrade(&file.quality, &new) {
                continue;
            }
            if propers == ProperDownloadTypes::DoNotUpgrade {
                return reject("Repack downloading is disabled");
            }
            let Some(file_group) = file.release_group.as_deref().filter(|g| !g.trim().is_empty()) else {
                return reject("Unable to determine release group for the existing file");
            };
            let Some(group) = group.as_deref().filter(|g| !g.trim().is_empty()) else {
                return reject("Unable to determine release group for this release");
            };
            if !file_group.eq_ignore_ascii_case(group) {
                return reject(format!(
                    "Release is a repack for a different release group. Release Group: {group}. File release group: {file_group}"
                ));
            }
        }
    }
    accept()
}

fn retention(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.protocol != Protocol::Usenet {
        return accept();
    }
    let retention = cx.catalog.base.config.indexer.retention;
    let age = (cx.catalog.base.now - release.publish_date).num_days();
    if retention > 0 && age > retention {
        return reject("Older than configured retention");
    }
    accept()
}

fn torrent_seeding(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    if release.protocol != Protocol::Torrent || release.indexer_id == 0 {
        return accept();
    }
    let Some(minimum) = cx
        .catalog
        .base
        .indexer(release.indexer_id)
        .and_then(|i| i.minimum_seeders)
    else {
        return accept();
    };
    if let Some(seeders) = release.seeders {
        if seeders < minimum {
            return reject(format!(
                "Not enough seeders: {seeders}. Minimum seeders: {minimum}"
            ));
        }
    }
    accept()
}

fn upgrade_allowed(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let new = cx.remote.quality();
    for album in cx.remote.albums.iter() {
        let missing = cx.lookup.tracks_missing(album.album.id)?;
        let files = cx.lookup.track_files(album.album.id)?;
        if !missing && !files.is_empty() {
            let current = current_qualities(&files);
            if !is_upgrade_allowed(cx.catalog, cx.profile, &current, &new) {
                return reject("Existing files and the Quality profile does not allow upgrades");
            }
        }
    }
    accept()
}

fn upgrade_disk(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let new = cx.remote.quality();
    for album in cx.remote.albums.iter() {
        let missing = cx.lookup.tracks_missing(album.album.id)?;
        let files = cx.lookup.track_files(album.album.id)?;
        if !missing && !files.is_empty() {
            let current = current_qualities(&files);
            if !is_upgradable(cx.catalog, cx.profile, &current, &new) {
                return reject(format!(
                    "Existing files on disk is of equal or higher preference: {}",
                    qualities_string(&current)
                ));
            }
        }
    }
    accept()
}

fn year_match(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(year) = cx.remote.parsed.as_ref().and_then(|p| p.release_year) else {
        return accept();
    };
    for album in cx.remote.albums.iter() {
        let m = match_album(album, Some(year));
        if !m.is_match {
            return reject(m.rejection_reason.unwrap_or_default());
        }
        // A difference above the fuzzy limit is only logged.
        let _ = m.year_difference.is_some_and(|d| d > FUZZY_MATCH_MAX_YEAR_DIFF);
    }
    accept()
}

fn delay(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if cx.search.is_some_and(|s| s.user_invoked) {
        return accept();
    }
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    let profile = cx.catalog.delay_profile_for(&artist.tags);
    let p = cx.remote.release.protocol;
    let wait = profile.delay(p);
    if wait == 0 {
        return accept();
    }
    let new = cx.remote.quality();
    let preferred = profile.is_preferred(p);
    if preferred {
        for album in cx.remote.albums.iter() {
            for file in cx.lookup.track_files(album.album.id)? {
                let same = crate::profile::index_of(cx.profile, new.quality_id)
                    == crate::profile::index_of(cx.profile, file.quality.quality_id);
                if same
                    && new
                        .real
                        .cmp(&file.quality.real)
                        .then(new.version.cmp(&file.quality.version))
                        == std::cmp::Ordering::Greater
                {
                    return accept();
                }
            }
        }
    }
    if profile.bypass_if_highest_quality && preferred {
        let last = cx
            .profile
            .items
            .iter()
            .rev()
            .find(|i| i.allowed)
            .and_then(|i| crate::profile::qualities_of(i).last().copied());
        if let Some(last) = last {
            if crate::profile::index_of(cx.profile, new.quality_id)
                >= crate::profile::index_of(cx.profile, last)
            {
                return accept();
            }
        }
    }
    if profile.bypass_if_above_custom_format_score
        && preferred
        && cx.remote.custom_format_score >= profile.minimum_custom_format_score
    {
        return accept();
    }
    let minutes =
        |d: chrono::DateTime<chrono::Utc>| (cx.catalog.base.now - d).num_milliseconds() as f64 / 60_000.0;
    if let Some(oldest) = cx.lookup.oldest_pending(artist.id, &cx.remote.album_ids())? {
        if minutes(oldest) > wait as f64 {
            return accept();
        }
    }
    if minutes(cx.remote.release.publish_date) < wait as f64 {
        return reject_temporarily("Waiting for better quality release");
    }
    accept()
}

fn deleted_track_file(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if !cx.catalog.auto_unmonitor_previously_downloaded_tracks || cx.search.is_some() {
        return accept();
    }
    for album in cx.remote.albums.iter() {
        for file in cx.lookup.track_files(album.album.id)? {
            if !std::path::Path::new(&file.path).exists() {
                return reject_temporarily("Artist is not monitored");
            }
        }
    }
    accept()
}

fn history(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if cx.search.is_some() {
        return accept();
    }
    let cdh = cx.catalog.base.config.enable_completed_download_handling;
    let new = cx.remote.quality();
    for album in cx.remote.albums.iter() {
        let Some(recent) = cx.lookup.history(album.album.id)?.into_iter().next() else {
            continue;
        };
        if recent.event_type != history_event::GRABBED {
            continue;
        }
        let is_recent = recent.date > cx.catalog.base.now - chrono::Duration::hours(12);
        if !is_recent && cdh {
            continue;
        }
        let current = [recent.quality];
        let quality = quality_model_string(&recent.quality);
        if !cutoff_not_met(cx.profile, &current, Some(&new)) {
            return reject(if is_recent {
                format!("Recent grab event in history already meets cutoff: {quality}")
            } else {
                format!("CDH is disabled and grab event in history already meets cutoff: {quality}")
            });
        }
        if !is_upgradable(cx.catalog, cx.profile, &current, &new) {
            return reject(if is_recent {
                format!("Recent grab event in history is of equal or higher quality: {quality}")
            } else {
                format!("CDH is disabled and grab event in history is of equal or higher quality: {quality}")
            });
        }
    }
    accept()
}

fn indexer_tag(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let release = &cx.remote.release;
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    if release.indexer_id == 0 {
        return accept();
    }
    let Some(indexer) = cx.catalog.base.indexer(release.indexer_id) else {
        return accept();
    };
    if !indexer.tags.is_empty() && !indexer.tags.iter().any(|t| artist.tags.contains(t)) {
        return reject("Artist tags do not match any of the indexer tags");
    }
    accept()
}

fn monitored_album(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    // A search for monitored albums only is never made here: Lidarr's
    // searches leave `MonitoredEpisodesOnly` false.
    if cx.search.is_some() {
        return accept();
    }
    let Some(artist) = &cx.remote.artist else {
        return accept();
    };
    if !artist.monitored {
        return reject("Artist is not monitored");
    }
    let monitored = cx.remote.albums.iter().filter(|a| a.album.monitored).count();
    if monitored == cx.remote.albums.len() {
        return accept();
    }
    reject("Album is not monitored")
}

fn proper(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    if cx.search.is_some() {
        return accept();
    }
    let propers = cx.catalog.base.config.download_propers_and_repacks;
    if propers == ProperDownloadTypes::DoNotPrefer {
        return accept();
    }
    let new = cx.remote.quality();
    let week_ago = cx.catalog.base.now.date_naive() - chrono::Duration::days(7);
    for album in cx.remote.albums.iter() {
        for file in cx.lookup.track_files(album.album.id)? {
            if is_revision_upgrade(&file.quality, &new) {
                if propers == ProperDownloadTypes::DoNotUpgrade {
                    return reject("Proper downloading is disabled");
                }
                if file.date_added.is_some_and(|d| d.date_naive() < week_ago) {
                    return reject("Proper for old file");
                }
            }
        }
    }
    accept()
}

fn album_requested(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(search) = cx.search else {
        return accept();
    };
    let requested: Vec<i64> = search.albums.iter().map(|a| a.album.id).collect();
    if !cx.remote.albums.iter().any(|a| requested.contains(&a.album.id)) {
        return reject("Album wasn't requested");
    }
    accept()
}

fn artist(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(search) = cx.search else {
        return accept();
    };
    if cx
        .remote
        .artist
        .as_ref()
        .is_some_and(|a| a.id != search.artist.id)
    {
        return reject("Wrong artist");
    }
    accept()
}

fn single_album_search_match(cx: &Context) -> anyhow::Result<Option<MusicRejection>> {
    let Some(title) = cx.search.and_then(|s| s.album_title.as_deref()) else {
        return accept();
    };
    let parsed = cx
        .remote
        .parsed
        .as_ref()
        .map(|p| p.album_title.as_str())
        .unwrap_or("");
    if clean_artist_name(title) != clean_artist_name(parsed) {
        return reject("Wrong album");
    }
    if parsed.is_empty() {
        return reject("Full artist pack");
    }
    accept()
}

/// Lidarr's decision-engine test vectors (`tests/vectors/lidarr/decisionengine`,
/// extracted by `scripts/port-vectors.py`), each case set up as its
/// fixture does. A method this module does not know fails the test.
#[cfg(test)]
pub(crate) mod vectors {
    use std::path::PathBuf;
    use std::sync::Arc;

    use chrono::{DateTime, TimeZone, Utc};
    use serde_json::Value;

    use super::*;
    use crate::decision::lookup::IndexerInfo;
    use crate::indexers::rss::ReleaseInfo;
    use crate::model::{ProfileItem, QualityDefinition, ReleaseProfile};
    use crate::music::decision::{BlocklistFacts, FileFacts, HistoryFacts, LibraryAlbum, ReleaseFacts};
    use crate::music::store::{Album, Artist, ArtistMetadata};

    pub(crate) struct NoLibrary;

    impl MusicLookup for NoLibrary {
        fn artists(&self) -> anyhow::Result<Arc<[Artist]>> {
            Ok(Arc::from(Vec::new()))
        }
        fn aliases(&self, _: i64) -> Vec<String> {
            Vec::new()
        }
        fn albums_of(&self, _: &Artist) -> anyhow::Result<Arc<[LibraryAlbum]>> {
            Ok(Arc::from(Vec::new()))
        }
        fn track_files(&self, _: i64) -> anyhow::Result<Vec<FileFacts>> {
            Ok(Vec::new())
        }
        fn tracks_missing(&self, _: i64) -> anyhow::Result<bool> {
            Ok(true)
        }
        fn history(&self, _: i64) -> anyhow::Result<Vec<HistoryFacts>> {
            Ok(Vec::new())
        }
        fn blocklist(&self, _: i64) -> anyhow::Result<Vec<BlocklistFacts>> {
            Ok(Vec::new())
        }
        fn oldest_pending(&self, _: i64, _: &[i64]) -> anyhow::Result<Option<DateTime<Utc>>> {
            Ok(None)
        }
    }

    pub(crate) fn today() -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2026, 11, 11, 0, 0, 0).unwrap()
    }

    /// `Quality.<member>`, by its name.
    pub(crate) fn quality_id(v: &Value) -> i64 {
        let member = v["member"].as_str().expect("a quality member");
        let name = match member {
            "MP3_VBR" => "MP3-VBR-V0".to_string(),
            m => m.replace('_', "-"),
        };
        crate::music::quality::ALL
            .iter()
            .find(|q| q.name.eq_ignore_ascii_case(&name))
            .unwrap_or_else(|| panic!("unknown quality {member}"))
            .id
    }

    pub(crate) fn model(id: i64, version: i64) -> QualityModel {
        QualityModel {
            quality_id: id,
            version,
            real: 0,
            is_repack: false,
        }
    }

    /// `QualityFixture.GetDefaultQualities(allowed...)`: every quality, by
    /// weight, those named allowed (all when none is).
    pub(crate) fn profile(allowed: &[i64], cutoff: i64) -> QualityProfile {
        let mut all: Vec<_> = crate::music::quality::ALL.iter().collect();
        all.sort_by_key(|q| q.weight);
        QualityProfile {
            id: 1,
            name: "Test".into(),
            cutoff,
            upgrade_allowed: true,
            items: all
                .iter()
                .map(|q| ProfileItem {
                    id: None,
                    name: None,
                    quality: Some(q.id),
                    items: Vec::new(),
                    allowed: allowed.is_empty() || allowed.contains(&q.id),
                })
                .collect(),
            format_items: Vec::new(),
            min_format_score: 0,
            cutoff_format_score: 0,
            min_upgrade_format_score: 0,
        }
    }

    pub(crate) fn artist() -> Artist {
        Artist {
            id: 1,
            clean_name: "artist".into(),
            sort_name: None,
            path: "/music/Artist".into(),
            monitored: true,
            monitor_new_items: 0,
            quality_profile_id: 1,
            metadata_profile_id: 1,
            tags: Vec::new(),
            added: None,
            add_options: Value::Null,
            last_info_sync: None,
            metadata: ArtistMetadata {
                id: 1,
                foreign_artist_id: String::new(),
                name: "Artist".into(),
                overview: None,
                disambiguation: None,
                artist_type: None,
                status: 0,
                images: Value::Null,
                links: Value::Null,
                genres: Value::Null,
                ratings: Value::Null,
                members: Value::Null,
            },
        }
    }

    pub(crate) fn album(id: i64, release_date: Option<DateTime<Utc>>, duration: i64) -> LibraryAlbum {
        LibraryAlbum {
            album: Album {
                id,
                foreign_album_id: String::new(),
                artist_metadata_id: 1,
                artist_id: 1,
                title: "Test Album".into(),
                overview: None,
                disambiguation: None,
                images: Value::Null,
                links: Value::Null,
                genres: Value::Null,
                ratings: Value::Null,
                monitored: true,
                any_release_ok: true,
                profile_id: 1,
                album_type: "Album".into(),
                secondary_types: Value::Null,
                release_date: release_date.map(crate::time::format_utc),
                added: None,
                add_options: Value::Null,
                last_search_time: None,
            },
            clean_title: "testalbum".into(),
            releases: vec![ReleaseFacts {
                id,
                duration,
                monitored: true,
                release_date: None,
                track_count: 10,
            }],
        }
    }

    pub(crate) fn remote(title: &str, albums: Vec<LibraryAlbum>, quality: QualityModel) -> RemoteAlbum {
        let mut remote = RemoteAlbum::new(ReleaseInfo {
            title: title.into(),
            ..ReleaseInfo::default()
        });
        let mut parsed = crate::music::parser::parse_album_title("Artist - Test Album (2020) FLAC")
            .expect("a parsable title");
        parsed.quality.quality = quality;
        remote.parsed = Some(parsed);
        remote.artist = Some(Arc::new(artist()));
        remote.albums = albums.into();
        remote
    }

    fn accepted(spec: Spec, catalog: &MusicCatalog, remote: &RemoteAlbum, profile: &QualityProfile) -> bool {
        let cx = Context {
            catalog,
            lookup: &NoLibrary,
            remote,
            search: None,
            profile,
        };
        spec(&cx).expect("the specification").is_none()
    }

    pub(crate) fn catalog() -> MusicCatalog {
        let mut catalog = MusicCatalog::default();
        catalog.base.now = today();
        catalog
    }

    fn indexer(minimum_seeders: Option<i64>) -> IndexerInfo {
        IndexerInfo {
            id: 1,
            name: "Indexer".into(),
            tags: Vec::new(),
            minimum_seeders,
            multi_languages: Vec::new(),
            seed_ratio: None,
            seed_time: None,
            season_pack_seed_time: None,
        }
    }

    fn int(v: &Value) -> i64 {
        const CONSTANTS: &[(&str, i64)] = &[
            ("TWENTY_MINUTE_EP_MILLIS", 20 * 60 * 1000),
            ("FORTY_FIVE_MINUTE_LP_MILLIS", 45 * 60 * 1000),
        ];
        match v.get("ident").and_then(Value::as_str) {
            Some(name) => {
                CONSTANTS
                    .iter()
                    .find(|(n, _)| *n == name)
                    .unwrap_or_else(|| panic!("unknown constant {name}"))
                    .1
            }
            None => v.as_i64().expect("an integer"),
        }
    }

    /// One case; `None` when the method is unknown.
    fn run(method: &str, a: &[Value]) -> Option<bool> {
        let mp3_192 = quality_id(&serde_json::json!({"member": "MP3_192"}));
        Some(match method {
            // AcceptableSize: MP3-192 between 150 and 210 kbps; one, two or
            // six albums of the runtime.
            "single_album" | "multi_album" | "multiset_album" => {
                let count = match method {
                    "single_album" => 1,
                    "multi_album" => 2,
                    _ => 6,
                };
                let mut catalog = catalog();
                catalog.base.definitions = vec![QualityDefinition {
                    id: 1,
                    quality_id: mp3_192,
                    title: "MP3-192".into(),
                    min_size: Some(150.0),
                    max_size: Some(210.0),
                    preferred_size: None,
                }];
                let albums = (0..count).map(|i| album(i, None, int(&a[0]))).collect();
                let mut remote = remote("Artist - Album", albums, model(mp3_192, 2));
                remote.release.size = int(&a[1]) * 1024 * 1024;
                accepted(acceptable_size, &catalog, &remote, &profile(&[], mp3_192))
                    == a[2].as_bool().unwrap()
            }
            // EarlyRelease: the album out today, the indexer's limit 5 days.
            "should_return_true_if_publish_date_above_or_equal_to_limit"
            | "should_return_false_if_publish_date_belove_limit"
            | "should_return_true_if_limit_null" => {
                let mut catalog = catalog();
                if method != "should_return_true_if_limit_null" {
                    catalog.early_release_limits.insert(1, 5);
                }
                let mut remote = remote(
                    "Artist - Album [FLAC-RlsGrp]",
                    vec![album(1, Some(today()), 0)],
                    model(mp3_192, 1),
                );
                remote.release.indexer_id = 1;
                remote.release.protocol = Protocol::Torrent;
                remote.release.publish_date = today() + chrono::Duration::days(int(&a[0]));
                let ok = accepted(early_release, &catalog, &remote, &profile(&[], mp3_192));
                ok == (method != "should_return_false_if_publish_date_belove_limit")
            }
            "should_allow_if_quality_is_defined_in_profile"
            | "should_not_allow_if_quality_is_not_defined_in_profile" => {
                let allowed: Vec<i64> = ["MP3_192", "MP3_256", "MP3_320"]
                    .iter()
                    .map(|m| quality_id(&serde_json::json!({ "member": m })))
                    .collect();
                let remote = remote("Artist - Album", Vec::new(), model(quality_id(&a[0]), 2));
                let profile = profile(&allowed, allowed[2]);
                accepted(quality_allowed, &catalog(), &remote, &profile)
                    == (method == "should_allow_if_quality_is_defined_in_profile")
            }
            // ReleaseRestrictions: an untagged profile on the title.
            "should_ignore_case_when_matching_required"
            | "should_ignore_case_when_matching_ignored"
            | "should_match_perl_regex" => {
                let terms: Vec<String> = a[0].as_str().unwrap().split(',').map(String::from).collect();
                let ignored = method == "should_ignore_case_when_matching_ignored";
                let mut catalog = catalog();
                catalog.base.release_profiles = vec![ReleaseProfile {
                    id: 1,
                    name: None,
                    enabled: true,
                    required: if ignored { Vec::new() } else { terms.clone() },
                    ignored: if ignored { terms } else { Vec::new() },
                    indexer_id: 0,
                    tags: Vec::new(),
                }];
                let remote = remote(
                    "Dexter.S08E01.EDITED.WEBRip.x264-KYR",
                    Vec::new(),
                    model(mp3_192, 1),
                );
                let expected = match method {
                    "should_match_perl_regex" => a[1].as_bool().unwrap(),
                    _ => !ignored,
                };
                accepted(release_restrictions, &catalog, &remote, &profile(&[], mp3_192)) == expected
            }
            // TorrentSeeding: the indexer wants 5 seeders.
            "should_return_true_if_seeds_above_or_equal_to_limit"
            | "should_return_false_if_seeds_belove_limit" => {
                let mut catalog = catalog();
                catalog.base.indexers = vec![indexer(Some(5))];
                let mut remote = remote("Artist - Album [FLAC-RlsGrp]", Vec::new(), model(mp3_192, 1));
                remote.release.indexer_id = 1;
                remote.release.protocol = Protocol::Torrent;
                remote.release.seeders = Some(int(&a[0]));
                accepted(torrent_seeding, &catalog, &remote, &profile(&[], mp3_192))
                    == (method == "should_return_true_if_seeds_above_or_equal_to_limit")
            }
            "IsUpgradeTest" => {
                let profile = profile(&[], quality_id(&a[4]));
                let current = model(quality_id(&a[0]), int(&a[1]));
                let new = model(quality_id(&a[2]), int(&a[3]));
                is_upgradable(&catalog(), &profile, &[current], &new) == a[5].as_bool().unwrap()
            }
            "should_handle_various_year_differences" => {
                let released = Utc.with_ymd_and_hms(int(&a[0]) as i32, 6, 15, 0, 0, 0).unwrap();
                // The fixture's album has no releases loaded: one without a
                // date would match any year.
                let mut subject = album(1, Some(released), 0);
                subject.releases.clear();
                let mut remote = remote(
                    "Artist - Test Album (2020) FLAC",
                    vec![subject],
                    model(mp3_192, 1),
                );
                remote.parsed.as_mut().unwrap().release_year = Some(int(&a[1]));
                accepted(year_match, &catalog(), &remote, &profile(&[], mp3_192)) == a[2].as_bool().unwrap()
            }
            _ => return None,
        })
    }

    #[test]
    fn the_originals_decision_vectors_pass() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../tests/vectors/lidarr/decisionengine");
        let mut failures = Vec::new();
        let mut checked = 0;
        for entry in std::fs::read_dir(&dir).expect("the vectors") {
            let path = entry.unwrap().path();
            let fixture: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
            for (method, body) in fixture["methods"].as_object().unwrap() {
                for case in body["cases"].as_array().unwrap() {
                    let a = case.as_array().cloned().unwrap_or_default();
                    match run(method, &a) {
                        None => failures.push(format!("{method}: unknown method")),
                        Some(false) => failures.push(format!("{method}{case}")),
                        Some(true) => checked += 1,
                    }
                }
            }
        }
        assert!(
            failures.is_empty(),
            "{} cases fail:\n{}",
            failures.len(),
            failures.join("\n")
        );
        assert!(checked >= 50, "only {checked} cases checked");
    }

    /// The library with one album's history.
    struct WithHistory(Vec<HistoryFacts>);

    impl MusicLookup for WithHistory {
        fn artists(&self) -> anyhow::Result<Arc<[Artist]>> {
            NoLibrary.artists()
        }
        fn aliases(&self, id: i64) -> Vec<String> {
            NoLibrary.aliases(id)
        }
        fn albums_of(&self, a: &Artist) -> anyhow::Result<Arc<[LibraryAlbum]>> {
            NoLibrary.albums_of(a)
        }
        fn track_files(&self, id: i64) -> anyhow::Result<Vec<FileFacts>> {
            NoLibrary.track_files(id)
        }
        fn tracks_missing(&self, id: i64) -> anyhow::Result<bool> {
            NoLibrary.tracks_missing(id)
        }
        fn history(&self, _: i64) -> anyhow::Result<Vec<HistoryFacts>> {
            Ok(self.0.clone())
        }
        fn blocklist(&self, id: i64) -> anyhow::Result<Vec<BlocklistFacts>> {
            NoLibrary.blocklist(id)
        }
        fn oldest_pending(&self, a: i64, ids: &[i64]) -> anyhow::Result<Option<DateTime<Utc>>> {
            NoLibrary.oldest_pending(a, ids)
        }
    }

    fn q(member: &str) -> i64 {
        quality_id(&serde_json::json!({ "member": member }))
    }

    /// `QueueSpecificationFixture`: a release of the same album queued at
    /// a better quality rejects; at a worse one, it does not.
    #[test]
    fn a_queued_release_of_the_album_rejects_what_is_not_better() {
        let profile = profile(&[], q("FLAC"));
        let subject = remote("Artist - Album", vec![album(1, None, 0)], model(q("MP3_256"), 1));
        for (queued, accepted_expected) in [(q("MP3_320"), false), (q("MP3_192"), true)] {
            let mut catalog = catalog();
            catalog.queue = vec![crate::music::decision::QueuedAlbum {
                artist_id: 1,
                album_ids: vec![1],
                quality: model(queued, 1),
                size: 0,
                failed_pending: false,
            }];
            assert_eq!(
                accepted(queue, &catalog, &subject, &profile),
                accepted_expected,
                "queued {queued}"
            );
        }
    }

    /// `HistorySpecificationFixture`: a recent grab of a better quality
    /// rejects an RSS release; a search ignores the history.
    #[test]
    fn a_recent_grab_rejects_what_is_not_better() {
        let profile = profile(&[], q("FLAC"));
        let catalog = catalog();
        let subject = remote("Artist - Album", vec![album(1, None, 0)], model(q("MP3_256"), 1));
        let grabbed = HistoryFacts {
            event_type: history_event::GRABBED,
            date: today() - chrono::Duration::hours(1),
            quality: model(q("MP3_320"), 1),
            download_id: None,
            source_title: "Artist - Album".into(),
        };
        let lookup = WithHistory(vec![grabbed.clone()]);
        let cx = Context {
            catalog: &catalog,
            lookup: &lookup,
            remote: &subject,
            search: None,
            profile: &profile,
        };
        let rejection = history(&cx).unwrap().expect("rejected");
        assert_eq!(
            rejection.message,
            "Recent grab event in history is of equal or higher quality: MP3-320 v1"
        );
        let worse = WithHistory(vec![HistoryFacts {
            quality: model(q("MP3_192"), 1),
            ..grabbed
        }]);
        let cx = Context { lookup: &worse, ..cx };
        assert!(history(&cx).unwrap().is_none());
    }
}
