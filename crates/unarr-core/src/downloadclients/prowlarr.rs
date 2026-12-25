//! The tests of Prowlarr's clients. Prowlarr imports nothing, so they ask
//! less than the other applications' (nothing about folders or about what a
//! client does with a finished download), but they look at the mapped
//! categories, and they have words of their own.

use super::nzbget::Nzbget;
use super::qbittorrent::QBittorrent;
use super::sabnzbd::{self, Sabnzbd};
use super::transmission::Transmission;
use super::version::Version;
use super::{Client, ClientError, ClientResult, ClientSettings};
use crate::validation::{has_errors, ValidationFailure};

/// `DownloadClientBase.Test`, `ValidateCategories` included.
pub(super) async fn test(client: &Client<'_>, failures: &mut Vec<ValidationFailure>) -> ClientResult<()> {
    let mapped = &client.definition.categories;
    let mapped = mapped.iter().map(|m| m.client_category.as_deref().unwrap_or(""));
    let (blank, mapped): (Vec<&str>, Vec<&str>) = mapped.partition(|m| m.trim().is_empty());
    failures.extend(
        blank
            .iter()
            .map(|_| ValidationFailure::error("", "Category can not be empty")),
    );
    match &client.definition.settings {
        ClientSettings::Sabnzbd(s) => {
            let sab = Sabnzbd::new(client, s);
            failures.extend(sab_version(&sab).await);
            failures.extend(sab.test_authentication().await?);
            failures.extend(sab_settings(&sab).await?);
            failures.extend(sab_categories(&sab, &s.category, &mapped).await?);
        }
        ClientSettings::Nzbget(s) => {
            let nzbget = Nzbget::new(client, s);
            failures.extend(nzbget_connection(&nzbget).await);
            let known = Nzbget::categories(&nzbget.config().await?);
            let known: Vec<&str> = known.iter().map(|c| c.name.as_str()).collect();
            let missing = missing_category(&known, &s.category, &mapped, "NZBGet", nzbget.base_url(""));
            failures.extend(missing);
            failures.extend(nzbget.test_settings().await?);
        }
        ClientSettings::QBittorrent(s) => {
            let qbittorrent = QBittorrent::new(client, s);
            let categories = !s.category.trim().is_empty() || !client.definition.categories.is_empty();
            failures.extend(qbittorrent_connection(&qbittorrent, categories).await);
            if has_errors(failures) {
                return Ok(());
            }
            failures.extend(qbittorrent_categories(&qbittorrent, &s.category, &mapped).await?);
            let queue = qbittorrent.test_priority_support().await.map(|f| {
                if f.property_name.is_empty() {
                    return f;
                }
                ValidationFailure::error("Priority", "Queueing not enabled")
                    .with_detail(f.detailed_description.as_deref().unwrap_or(""))
            });
            failures.extend(queue);
            failures.extend(qbittorrent.test_get_torrents().await);
        }
        ClientSettings::Transmission(s) => {
            let transmission = Transmission::new(client, s);
            let failure = transmission.test_connection().await;
            failures.extend(failure.map(|f| match f.error_message.as_str() {
                "Authentication Failure" => ValidationFailure::error("Username", "Authentication failure").with_detail(
                    "Please verify your username and password. Also verify if the host running Prowlarr isn't blocked from accessing Transmission by WhiteList limitations in the Transmission configuration.",
                ),
                m if m.starts_with("Transmission version should be") => {
                    ValidationFailure::error("", "Transmission version not supported, should be 2.40 or higher.")
                }
                _ => f,
            }));
            if !has_errors(failures) {
                failures.extend(transmission.test_get_torrents().await);
            }
        }
    }
    Ok(())
}

/// `TestCategory` of the clients that have to know a category already.
fn missing_category(
    known: &[&str],
    category: &str,
    mapped: &[&str],
    name: &str,
    link: String,
) -> Option<ValidationFailure> {
    let (property, which) = if mapped.iter().any(|m| !known.contains(m)) {
        ("", "A mapped category")
    } else if !category.trim().is_empty() && !known.contains(&category) {
        ("Category", "The category")
    } else {
        return None;
    };
    let mut failure = ValidationFailure::error(property, "Category does not exist").with_detail(&format!(
        "{which} you entered doesn't exist in {name}. Go to {name} to create it."
    ));
    failure.info_link = Some(link);
    Some(failure)
}

async fn sab_version(sab: &Sabnzbd<'_>) -> Option<ValidationFailure> {
    let raw = match sab.version().await {
        Ok(raw) => raw,
        Err(e) => {
            tracing::error!(error = %e, exception_type = e.exception_type(), "unable to connect to SABnzbd");
            return Some(
                ValidationFailure::error("Host", "Unable to connect to SABnzbd").with_detail(e.message()),
            );
        }
    };
    let Some(version) = sabnzbd::parse_version(&raw) else {
        return Some(ValidationFailure::error(
            "Version",
            &format!("Unknown Version: {raw}"),
        ));
    };
    if raw.eq_ignore_ascii_case("develop") {
        return Some(
            ValidationFailure::warning("Version", "SABnzbd develop version, assuming version 1.1.0 or higher.")
                .with_detail("Prowlarr may not be able to support new features added to SABnzbd when running develop versions."),
        );
    }
    (version.major < 1 && version.minor < 7).then(|| {
        ValidationFailure::error(
            "Version",
            &format!("Version 0.7.0+ is required, but found: {version}"),
        )
    })
}

async fn sab_settings(sab: &Sabnzbd<'_>) -> ClientResult<Option<ValidationFailure>> {
    if !sab.config().await?.pre_check || sab.has_version(1, 1).await? {
        return Ok(None);
    }
    let mut failure = ValidationFailure::error("", "Disable 'Check before download' option in SABnzbd").with_detail(
        "Using Check before download affects Prowlarr ability to track new downloads. Also SABnzbd recommends 'Abort jobs that cannot be completed' instead since it's more effective.",
    );
    failure.info_link = Some(sab.base_url("config/switches/"));
    Ok(Some(failure))
}

async fn sab_categories(
    sab: &Sabnzbd<'_>,
    category: &str,
    mapped: &[&str],
) -> ClientResult<Option<ValidationFailure>> {
    let config = sab.config().await?;
    let known = sab.categories(&config).await?;
    let known: Vec<&str> = known.iter().map(|c| c.name.as_str()).collect();
    let missing = missing_category(&known, category, mapped, "Sabnzbd", sab.base_url(""));
    if missing.is_some() {
        return Ok(missing);
    }
    let sorted = [
        ("TV", config.enable_tv_sorting, &config.tv_categories),
        ("Movie", config.enable_movie_sorting, &config.movie_categories),
        ("Date", config.enable_date_sorting, &config.date_categories),
    ];
    let sorted = sorted
        .into_iter()
        .find(|(_, on, categories)| *on && sabnzbd::contains_category(categories, category));
    Ok(sorted.map(|(kind, _, _)| {
        let mut failure = ValidationFailure::error("Category", &format!("Disable {kind} Sorting")).with_detail(&format!(
            "You must disable SABnzbd {kind} Sorting for the category Prowlarr uses to prevent import issues. Go to SABnzbd to fix it."
        ));
        failure.info_link = Some(sab.base_url("config/sorting/"));
        failure
    }))
}

async fn nzbget_connection(nzbget: &Nzbget<'_>) -> Option<ValidationFailure> {
    let failure = nzbget.test_connection().await?;
    Some(match failure.error_message.as_str() {
        "Authentication Failure" => ValidationFailure::error("Username", "Authentication failed"),
        m if m.starts_with("NZBGet version should be") => {
            ValidationFailure::error("", "NZBGet version too low, need 12.0 or higher")
        }
        _ => failure,
    })
}

async fn qbittorrent_connection(
    qbittorrent: &QBittorrent<'_>,
    categories: bool,
) -> Option<ValidationFailure> {
    match qbittorrent.api_version().await {
        Ok(version) if version < Version::new(1, 5) => Some(
            ValidationFailure::error("Host", "Unsupported client version")
                .with_detail("Please upgrade to qBittorrent version 3.2.4 or higher."),
        ),
        Ok(version) if version < Version::new(1, 6) && categories => Some(
            ValidationFailure::error("Category", "Category is not supported").with_detail(
                "Labels are not supported until qBittorrent version 3.3.0. Please upgrade or try again with an empty Category.",
            ),
        ),
        Ok(_) => None,
        Err(ClientError::Authentication(e)) => {
            tracing::error!(error = %e, exception_type = "NzbDrone.Core.Download.Clients.DownloadClientAuthenticationException", "qBittorrent authentication failed");
            let property = if qbittorrent.uses_api_key() { "ApiKey" } else { "Username" };
            Some(
                ValidationFailure::error(property, "Authentication failure")
                    .with_detail("Please verify your username and password."),
            )
        }
        Err(e) => {
            tracing::error!(error = %e.exception(), exception_type = e.exception_type(), "unable to test qBittorrent");
            Some(
                ValidationFailure::error("Host", "Unable to connect to qBittorrent").with_detail(e.message()),
            )
        }
    }
}

/// The categories qBittorrent does not have are made.
async fn qbittorrent_categories(
    qbittorrent: &QBittorrent<'_>,
    category: &str,
    mapped: &[&str],
) -> ClientResult<Option<ValidationFailure>> {
    let own = (!category.trim().is_empty()).then_some(("Category", category));
    let wanted: Vec<(&str, &str)> = mapped.iter().map(|m| ("", *m)).chain(own).collect();
    if wanted.is_empty() || qbittorrent.api_version().await? < Version::new(2, 0) {
        return Ok(None);
    }
    let mut known = qbittorrent.labels().await?;
    for (property, name) in wanted {
        if known.contains_key(name) {
            continue;
        }
        qbittorrent.add_label(name).await?;
        known = qbittorrent.labels().await?;
        if !known.contains_key(name) {
            return Ok(Some(
                ValidationFailure::error(property, "Configuration of label failed")
                    .with_detail("Prowlarr was unable to add the label to qBittorrent."),
            ));
        }
    }
    Ok(None)
}
