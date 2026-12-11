//! Background updates and shared installation for verified GitHub catalogs.
use std::os::unix::fs::OpenOptionsExt;
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};

use crate::{
    catalog_release::{self, CatalogRelease},
    devices::catalog,
    hub::Hub,
};
use anyhow::Result;

const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
const LAST_CHECK: &str = ".catalog-last-check";

pub(crate) struct StagedCatalog(pub PathBuf);

impl StagedCatalog {
    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for StagedCatalog {
    fn drop(&mut self) {
        for path in [&self.0, &self.0.with_extension("backup")] {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// The caller holds UPDATE_LOCK across selection, download and installation.
pub(crate) fn install_release(hub: &Hub, release: &CatalogRelease) -> Result<Option<usize>> {
    let version = &release.changes.version;
    if catalog::active_version().as_deref() == Some(version) {
        return Ok(None);
    }
    let directory = hub.data_directory();
    std::fs::create_dir_all(directory)?;
    let suffix = u64::from_le_bytes(crate::store::random_bytes::<8>());
    let path = directory.join(format!(".catalog-{suffix:016x}.next"));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    let staged = StagedCatalog(path);
    release.download(&mut file)?;
    drop(file);
    update_profiles(hub, || {
        catalog::activate(directory, staged.path(), Some(version))
    })
    .map(Some)
}

/// Republish changed devices via the existing MQTT discovery diff and web events.
pub(crate) fn update_profiles<T>(hub: &Hub, update: impl FnOnce() -> Result<T>) -> Result<T> {
    let devices = hub.catalog_devices();
    let previous: Vec<_> = devices.iter().map(catalog::revision).collect();
    let result = update()?;
    for (device, revision) in devices.iter().zip(previous) {
        if catalog::revision(device) != revision {
            hub.republish(&device.ieee);
        }
    }
    Ok(result)
}

fn first_delay(has_catalog: bool, last_check: Option<SystemTime>, now: SystemTime) -> Duration {
    if !has_catalog {
        return Duration::ZERO;
    }
    INTERVAL.saturating_sub(
        last_check
            .and_then(|then| now.duration_since(then).ok())
            .unwrap_or_default(),
    )
}

fn should_install_automatically(
    installed: Option<&str>,
    remote: &str,
    installed_at: Option<SystemTime>,
    published_at: Option<jiff::Timestamp>,
) -> bool {
    let Some(installed) = installed else {
        return true;
    };
    if installed == remote {
        return false;
    }
    // Version strings contain hashes, so they cannot establish which build is newer.
    installed_at
        .zip(published_at)
        .is_some_and(|(installed_at, published_at)| {
            jiff::Timestamp::try_from(installed_at)
                .is_ok_and(|installed_at| published_at > installed_at)
        })
}

pub(crate) async fn run(hub: Arc<Hub>) {
    let directory = hub.data_directory();
    let marker = directory.join(LAST_CHECK);
    let mut last_check = None;
    for path in [&marker, &directory.join(catalog::PACKED_FILE)] {
        if let Ok(modified) = tokio::fs::metadata(path)
            .await
            .and_then(|metadata| metadata.modified())
        {
            last_check = Some(modified);
            break;
        }
    }
    let first = first_delay(
        catalog::active_version().is_some(),
        last_check,
        SystemTime::now(),
    );
    let mut delay = first;
    let mut retry = Duration::from_secs(60);

    loop {
        tokio::time::sleep(delay).await;
        let update = catalog::UPDATE_LOCK.lock().await;
        let hub = hub.clone();
        let marker = marker.clone();
        let result = tokio::task::spawn_blocking(move || {
            let _update = update;
            let result = (|| -> Result<()> {
                if let Some(release) = catalog_release::latest()?
                    && should_install_automatically(
                        catalog::active_version().as_deref(),
                        &release.changes.version,
                        std::fs::metadata(hub.data_directory().join(catalog::PACKED_FILE))
                            .and_then(|metadata| metadata.modified()).ok(),
                        release.published_at,
                    )
                    && let Some(profiles) = install_release(&hub, &release)?
                {
                    tracing::info!(version = %release.changes.version, profiles, "Installed GitHub device catalog");
                }
                Ok(())
            })();
            if result.is_ok() && let Err(error) = std::fs::File::create(&marker) {
                tracing::debug!(%error, "Could not record last catalog check");
            }
            result
        }).await;
        if matches!(&result, Ok(Ok(()))) {
            delay = INTERVAL;
            retry = Duration::from_secs(60);
        } else {
            delay = retry;
            retry = (retry * 2).min(Duration::from_secs(3600));
        }
        match result {
            Ok(Err(error)) => tracing::warn!("Automatic catalog check failed: {error:#}"),
            Err(error) => tracing::warn!("Automatic catalog worker failed: {error}"),
            Ok(Ok(())) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_install_keeps_the_same_or_a_more_recent_local_package() {
        let now = SystemTime::UNIX_EPOCH + INTERVAL * 2;
        let earlier = jiff::Timestamp::try_from(now - INTERVAL).unwrap();
        let later = jiff::Timestamp::try_from(now + INTERVAL).unwrap();
        assert!(should_install_automatically(
            None,
            "remote",
            None,
            Some(earlier)
        ));
        assert!(!should_install_automatically(
            Some("remote"),
            "remote",
            Some(now),
            Some(later)
        ));
        assert!(!should_install_automatically(
            Some("local"),
            "remote",
            Some(now),
            Some(earlier)
        ));
        assert!(should_install_automatically(
            Some("local"),
            "remote",
            Some(now),
            Some(later)
        ));
    }

    #[test]
    fn first_boot_checks_immediately_and_existing_catalog_uses_daily_schedule() {
        let now = SystemTime::UNIX_EPOCH + INTERVAL * 2;
        let recent = now - Duration::from_secs(60);
        assert_eq!(first_delay(false, Some(recent), now), Duration::ZERO);
        assert_eq!(
            first_delay(true, Some(recent), now),
            INTERVAL - Duration::from_secs(60)
        );
        assert_eq!(first_delay(true, Some(now - INTERVAL), now), Duration::ZERO);
        assert_eq!(first_delay(true, Some(now + INTERVAL), now), INTERVAL);
    }
}
