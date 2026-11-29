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
    url: String,
}

fn catalog_version(tag: &str) -> Option<&str> {
    let version = tag.strip_prefix("catalog-")?;
    let (source, compiler) = version.strip_prefix("1-")?.split_once('-')?;
    let valid_hash = |hash: &str| {
        hash.len() == 12
            && hash
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    };
    (valid_hash(source) && valid_hash(compiler)).then_some(version)
}

fn release_from_metadata(bytes: &[u8]) -> Result<Option<CatalogRelease>> {
    let releases: Vec<GitHubRelease> =
        serde_json::from_slice(bytes).context("Invalid GitHub release response")?;
    let Some((release, version)) = releases.iter().find_map(|release| {
        (!release.draft && !release.prerelease)
            .then(|| catalog_version(&release.tag_name))
            .flatten()
            .map(|version| (release, version))
    }) else {
        return Ok(None);
    };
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
    let changes: ReleaseChanges = serde_json::from_str(
        release
            .body
            .as_deref()
            .context("GitHub release has no catalog notes")?,
    )
    .context("Invalid catalog release notes")?;
    ensure!(
        changes.version == version,
        "Catalog release version does not match its tag"
    );
    if let Some(compatibility) = &changes.compatibility {
        compatibility.check()?;
    }
    Ok(Some(CatalogRelease {
        changes,
        checksum,
        size: asset.size,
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
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=25");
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
    release_from_metadata(&metadata)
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
        release_from_metadata(releases.to_string().as_bytes())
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
