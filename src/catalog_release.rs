//! Fetch verified catalog releases from the fixed Zhub GitHub repository.

use std::io::{Read, Write};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, mpsc};
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::devices::catalog::MAX_PACKED_BYTES;

const REPO: &str = "spinline/zhub";
const MAX_METADATA_BYTES: u64 = 1024 * 1024;

#[derive(Deserialize)]
struct GitHubRelease {
    tag_name: String,
    draft: bool,
    prerelease: bool,
    published_at: Option<String>,
    body: Option<String>,
    assets: Vec<GitHubAsset>,
}

#[derive(Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
    size: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReleaseChanges {
    pub version: String,
    added: u64,
    changed: u64,
    removed: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compatibility: Option<crate::devices::catalog::Compatibility>,
}

#[derive(Serialize)]
pub(crate) struct CatalogRelease {
    pub changes: ReleaseChanges,
    pub checksum: String,
    size: u64,
    #[serde(skip)]
    pub published_at: Option<jiff::Timestamp>,
    #[serde(skip)]
    url: String,
}

fn catalog_version(tag: &str) -> Option<&str> {
    let version = tag.strip_prefix("catalog-v2-").or_else(|| tag.strip_prefix("catalog-"))?;
    let (source, compiler) = version.strip_prefix("1-")?.split_once('-')?;
    let valid_hash = |hash: &str| {
        hash.len() == 12
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    (valid_hash(source) && valid_hash(compiler)).then_some(version)
}

fn release_from_metadata(bytes: &[u8]) -> Result<(Option<CatalogRelease>, usize)> {
    let releases: Vec<GitHubRelease> =
        serde_json::from_slice(bytes).context("Invalid GitHub release response")?;
    let mut candidates = Vec::new();
    for release in &releases {
        if release.draft || release.prerelease {
            continue;
        }
        let Some(version) = catalog_version(&release.tag_name) else {
            continue;
        };
        let date = release.published_at.as_deref().map(str::parse::<jiff::Timestamp>).transpose()?;
        candidates.push((date, release, version));
    }
    candidates.sort_by_key(|entry| std::cmp::Reverse(entry.0));
    for (_, release, version) in candidates {
        if let Some(candidate) = parse_release(release, version)? {
            return Ok((Some(candidate), releases.len()));
        }
    }
    Ok((None, releases.len()))
}

fn keep_newest(newest: &mut Option<CatalogRelease>, candidate: CatalogRelease) {
    if newest
        .as_ref()
        .is_none_or(|current| candidate.published_at > current.published_at)
    {
        *newest = Some(candidate);
    }
}

// The public release description is Markdown. Pin the manifest to the same
// GitHub release as the package and verify both assets independently.
fn fetch_manifest(
    release: &GitHubRelease,
    fetch: impl FnOnce(&str, u64) -> Result<Vec<u8>>,
) -> Result<ReleaseChanges> {
    let url = format!("https://github.com/{REPO}/releases/download/{}/catalog-metadata.json", release.tag_name);
    let asset = release.assets.iter().find(|a| a.name == "catalog-metadata.json")
        .context("Missing catalog manifest")?;
    ensure!(asset.browser_download_url == url && (1..=16384).contains(&asset.size), "Invalid catalog manifest asset");
    let bytes = fetch(&url, asset.size)?;
    ensure!(bytes.len() as u64 == asset.size, "Incomplete catalog manifest");
    let digest = format!("sha256:{}", digest_hex(&Sha256::digest(&bytes)));
    ensure!(asset.digest.as_ref() == Some(&digest), "Catalog manifest checksum mismatch");
    let changes: ReleaseChanges = serde_json::from_slice(&bytes)?;
    ensure!(changes.compatibility.is_some(), "Missing catalog compatibility");
    Ok(changes)
}

fn parse_release(release: &GitHubRelease, version: &str) -> Result<Option<CatalogRelease>> {
    let changes: ReleaseChanges = if release.tag_name.starts_with("catalog-v2-") {
        fetch_manifest(release, |url, size| {
            curl(url, "20", size, true, |reader| {
                let mut bytes = Vec::with_capacity(size as usize);
                reader.take(size + 1).read_to_end(&mut bytes)?;
                Ok(bytes)
            })
        })?
    } else {
        serde_json::from_str(release.body.as_deref().context("GitHub release has no catalog notes")?)
            .context("Invalid catalog release notes")?
    };
    ensure!(
        changes.version == version,
        "Catalog release version does not match its tag"
    );
    if let Some(compatibility) = &changes.compatibility
        && compatibility.check().is_err()
    {
        tracing::debug!(version, "Skipping incompatible GitHub catalog");
        return Ok(None);
    }
    let url = format!(
        "https://github.com/{REPO}/releases/download/{}/device-catalog.zpc",
        release.tag_name
    );
    let asset = release
        .assets
        .iter()
        .find(|asset| asset.name == "device-catalog.zpc")
        .context("GitHub release has no catalog package")?;
    ensure!(
        asset.browser_download_url == url && (1..=MAX_PACKED_BYTES).contains(&asset.size),
        "Invalid GitHub catalog asset"
    );
    let checksum = asset
        .digest
        .as_deref()
        .and_then(|digest| digest.strip_prefix("sha256:"))
        .filter(|digest| digest.len() == 64 && digest.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .context("GitHub release has no valid SHA-256 digest")?
        .to_ascii_lowercase();
    Ok(Some(CatalogRelease {
        changes,
        checksum,
        size: asset.size,
        published_at: release
            .published_at
            .as_deref()
            .map(str::parse)
            .transpose()
            .context("Invalid GitHub catalog publication date")?,
        url,
    }))
}

pub(crate) fn curl<T>(
    url: &str,
    timeout: &str,
    max_size: u64,
    redirects: bool,
    read: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    curl_with_cancel(url, timeout, max_size, redirects, None, read)
}

pub(crate) fn curl_with_cancel<T>(
    url: &str,
    timeout: &str,
    max_size: u64,
    redirects: bool,
    cancel: Option<&AtomicBool>,
    read: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<T> {
    let mut command = Command::new("curl");
    command
        .args([
            "-q",
            "--fail",
            "--silent",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--connect-timeout",
            "8",
            "--max-time",
            timeout,
            "--max-filesize",
            &max_size.to_string(),
            "--user-agent",
            "zhub-catalog",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    if redirects {
        command.args(["--location", "--max-redirs", "4"]);
    }
    let child = command.arg(url).spawn().map_err(|error| match error.kind() {
        std::io::ErrorKind::NotFound => anyhow::anyhow!(
            "GitHub updates require curl on the hub. On Entware, install curl with working CA certificates."),
        _ => anyhow::Error::new(error).context("Cannot start curl"),
    })?;
    let (result, status) = read_child(child, cancel, read)?;
    let result = result?;
    ensure!(status.success(), "GitHub HTTPS request failed ({status})");
    Ok(result)
}

// The OTA reader can block in a pipe read even when curl has stopped receiving data.
fn read_child<T>(
    mut child: Child,
    cancel: Option<&AtomicBool>,
    read: impl FnOnce(&mut dyn Read) -> Result<T>,
) -> Result<(Result<T>, ExitStatus)> {
    let mut stdout = child.stdout.take().expect("curl stdout is piped");
    if let Some(cancel) = cancel {
        let child = Mutex::new(child);
        return std::thread::scope(|scope| {
            let (reader_done, finished) = mpsc::channel();
            let child_for_thread = &child;
            let watcher = std::thread::Builder::new()
                .name("ota-curl".into())
                .stack_size(128 * 1024)
                .spawn_scoped(scope, move || -> Result<ExitStatus> {
                    let mut child = child_for_thread.lock().unwrap();
                    let mut reader_finished = false;
                    loop {
                        if cancel.load(Ordering::Relaxed) {
                            let _ = child.kill();
                            child.wait().context("cannot reap cancelled curl")?;
                            anyhow::bail!("OTA cancelled");
                        }
                        if let Some(status) = child.try_wait().context("cannot poll curl")? {
                            return Ok(status);
                        }
                        if reader_finished {
                            std::thread::sleep(Duration::from_millis(100));
                            continue;
                        }
                        match finished.recv_timeout(Duration::from_millis(100)) {
                            Ok(true) => reader_finished = true,
                            Err(mpsc::RecvTimeoutError::Timeout) => {}
                            Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                                let _ = child.kill();
                                return child.wait().context("cannot reap curl");
                            }
                        }
                    }
                });
            let watcher = match watcher {
                Ok(watcher) => watcher,
                Err(error) => {
                    let mut child = child.lock().unwrap();
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error).context("cannot start OTA download monitor");
                }
            };
            let result = read(&mut stdout);
            drop(stdout);
            let _ = reader_done.send(result.is_ok());
            let status = watcher
                .join()
                .map_err(|_| anyhow::anyhow!("OTA download monitor failed"))??;
            ensure!(!cancel.load(Ordering::Relaxed), "OTA cancelled");
            Ok((result, status))
        });
    }
    let result = read(&mut stdout);
    drop(stdout);
    if result.is_err() {
        let _ = child.kill();
    }
    let status = child.wait().context("Cannot wait for curl")?;
    Ok((result, status))
}

pub(crate) fn latest() -> Result<Option<CatalogRelease>> {
    const PAGE_SIZE: usize = 25;
    let mut newest = None;
    for page in 1..=20 {
        let url = format!(
            "https://api.github.com/repos/{REPO}/releases?per_page={PAGE_SIZE}&page={page}"
        );
        let metadata = curl(&url, "20", MAX_METADATA_BYTES, false, |reader| {
            let mut bytes = Vec::new();
            reader
                .take(MAX_METADATA_BYTES + 1)
                .read_to_end(&mut bytes)?;
            ensure!(
                bytes.len() as u64 <= MAX_METADATA_BYTES,
                "GitHub release metadata is too large"
            );
            Ok(bytes)
        })?;
        let (release, count) = release_from_metadata(&metadata)?;
        if let Some(candidate) = release {
            keep_newest(&mut newest, candidate);
        }
        if count < PAGE_SIZE {
            return Ok(newest);
        }
    }
    if newest.is_some() {
        return Ok(newest);
    }
    anyhow::bail!("No compatible catalog found within the GitHub release search limit");
}

fn digest_hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl CatalogRelease {
    pub(crate) fn download(&self, file: &mut std::fs::File) -> Result<()> {
        curl(&self.url, "180", self.size, true, |reader| {
            self.copy_verified(reader, file)
        })?;
        file.sync_all()
            .context("Cannot sync the downloaded catalog")
    }

    fn copy_verified(&self, reader: &mut dyn Read, writer: &mut dyn Write) -> Result<()> {
        let mut chunk = [0u8; 8192];
        let mut bytes = 0;
        let mut digest = Sha256::new();
        loop {
            let read = reader.read(&mut chunk)?;
            if read == 0 {
                break;
            }
            bytes += read as u64;
            ensure!(
                bytes <= self.size,
                "Catalog download exceeded the GitHub asset size"
            );
            digest.update(&chunk[..read]);
            writer.write_all(&chunk[..read])?;
        }
        ensure!(bytes == self.size, "Catalog download is incomplete");
        ensure!(
            digest_hex(&digest.finalize()) == self.checksum,
            "Catalog checksum does not match GitHub"
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    const VERSION: &str = "1-0123456789ab-abcdef012345";

    fn fixture(package: &[u8]) -> Value {
        let tag = format!("catalog-{VERSION}");
        json!({
            "draft": false,
            "prerelease": false,
            "tag_name": tag,
            "body": json!({"version": VERSION, "added": 2, "changed": 1, "removed": 0}).to_string(),
            "assets": [{
                "name": "device-catalog.zpc",
                "browser_download_url": format!("https://github.com/{REPO}/releases/download/{tag}/device-catalog.zpc"),
                "digest": format!("sha256:{}", digest_hex(&Sha256::digest(package))),
                "size": package.len(),
            }],
        })
    }

    fn parse(releases: Value) -> Result<Option<CatalogRelease>> {
        release_from_metadata(releases.to_string().as_bytes()).map(|(release, _)| release)
    }

    #[test]
    fn cancel_kills_a_child_that_stalls_with_stdout_open() {
        let child = Command::new("/bin/sleep")
            .arg("10")
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let cancel = AtomicBool::new(false);
        let (reading, ready) = mpsc::channel();
        let started = std::time::Instant::now();
        std::thread::scope(|scope| {
            let cancel_from_thread = &cancel;
            scope.spawn(move || {
                ready.recv().unwrap();
                cancel_from_thread.store(true, Ordering::Relaxed);
            });
            let outcome = read_child(child, Some(&cancel), |pipe| {
                reading.send(()).unwrap();
                let mut byte = [0];
                std::io::Read::read_exact(pipe, &mut byte)?;
                Ok(())
            });
            assert_eq!(outcome.unwrap_err().to_string(), "OTA cancelled");
        });
        assert!(started.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn manifest_is_bound_to_the_release_and_checked_before_use() {
        let tag = format!("catalog-v2-{VERSION}");
        assert_eq!(catalog_version(&tag), Some(VERSION));
        let mut data = fixture(b"test");
        data["tag_name"] = json!(tag);
        let bytes = json!({"version":VERSION,"added":1,"changed":0,"removed":0,
            "compatibility":{"schema_version":2,"minimum_zhub_version":"0.1.7","required_capabilities":[]}}).to_string().into_bytes();
        data["assets"][0] = json!({"name":"catalog-metadata.json","size":bytes.len(),
            "browser_download_url":format!("https://github.com/{REPO}/releases/download/{tag}/catalog-metadata.json"),
            "digest":format!("sha256:{}",digest_hex(&Sha256::digest(&bytes)))});
        let mut release: GitHubRelease = serde_json::from_value(data).unwrap();
        assert_eq!(fetch_manifest(&release, |_,_| Ok(bytes.clone())).unwrap().version, VERSION);
        assert!(fetch_manifest(&release, |_,_| Ok(vec![0;bytes.len()])).is_err());
        release.assets[0].browser_download_url.push_str(".other");
        assert!(fetch_manifest(&release, |_,_| unreachable!()).is_err());
    }

    #[test]
    fn uses_only_published_catalogs_from_the_fixed_repository() {
        let mut draft = fixture(b"draft");
        draft["draft"] = json!(true);
        let release = parse(json!([draft, fixture(b"catalog")])).unwrap().unwrap();
        assert_eq!(release.changes.version, VERSION);
        assert_eq!(release.changes.added, 2);
        assert!(parse(json!([])).unwrap().is_none());

        let mut wrong_repo = fixture(b"catalog");
        wrong_repo["assets"][0]["browser_download_url"] =
            json!("https://github.com/other/zhub/device-catalog.zpc");
        assert!(parse(json!([wrong_repo])).is_err());
        let mut missing_digest = fixture(b"catalog");
        missing_digest["assets"][0]["digest"] = Value::Null;
        assert!(parse(json!([missing_digest])).is_err());
    }

    #[test]
    fn skips_incompatible_catalogs_to_find_the_latest_compatible_release() {
        let mut incompatible = fixture(b"newer");
        let version = "1-0123456789ab-111111111111";
        incompatible["tag_name"] = json!(format!("catalog-{version}"));
        incompatible["body"] = json!(json!({
            "version": version, "added": 1, "changed": 0, "removed": 0,
            "compatibility": {"schema_version": 2, "minimum_zhub_version": "999.0.0", "required_capabilities": []}
        }).to_string());
        assert!(parse(json!([incompatible.clone()])).unwrap().is_none());
        let mut compatible = fixture(b"compatible");
        compatible["published_at"] = json!("2026-11-29T09:00:00Z");
        let selected = parse(json!([incompatible, compatible])).unwrap().unwrap();
        assert_eq!(selected.changes.version, VERSION);
        assert_eq!(
            selected.published_at.unwrap().to_string(),
            "2026-11-29T09:00:00Z"
        );
    }

    #[test]
    fn uses_publication_time_instead_of_the_api_listing_order() {
        let mut older = fixture(b"older");
        older["published_at"] = json!("2026-11-29T01:00:00Z");
        let mut newer = fixture(b"newer");
        newer["published_at"] = json!("2026-11-29T14:00:00Z");
        let result = parse(json!([older, newer])).unwrap().unwrap();
        assert_eq!(result.checksum, digest_hex(&Sha256::digest(b"newer")));
    }

    #[test]
    fn streams_only_the_expected_size_and_digest() {
        let release = parse(json!([fixture(b"catalog")])).unwrap().unwrap();
        let mut out = Vec::new();
        release
            .copy_verified(&mut &b"catalog"[..], &mut out)
            .unwrap();
        assert_eq!(out, b"catalog");
        for invalid in [&b"overlong"[..], &b"short"[..], &b"wrong!!"[..]] {
            assert!(
                release
                    .copy_verified(&mut &invalid[..], &mut std::io::sink())
                    .is_err()
            );
        }
    }
}

#[test]
#[ignore = "requires the public GitHub release and HTTPS access"]
fn verify_published_catalog() -> Result<()> {
    let release = latest()?.context("No compatible catalog published")?;
    let suffix = u64::from_le_bytes(crate::store::random_bytes::<8>());
    let path = std::env::temp_dir().join(format!("zhub-catalog-{suffix:016x}.zpc"));
    let mut file = std::fs::File::create_new(&path)?;
    let staged = crate::catalog_update::StagedCatalog(path);
    release.download(&mut file)?;
    drop(file);
    let count = crate::devices::catalog::validate_packed(staged.path())?;
    println!("{} · {count} profiles · {}", release.changes.version, release.checksum);
    ensure!(count > 0, "Empty published catalog");
    Ok(())
}
