//! Zigbee OTA Upgrade server. Index and firmware are streamed independently.
use anyhow::{Context, Result, ensure};
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeSeed, SeqAccess, Visitor},
};
use sha2::{Digest, Sha512};
use std::{
    fmt,
    fs::{File, OpenOptions},
    io::{Read, Write},
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const INDEX: &str = "https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/index.json";
const IMAGE_ROOT: &str = "https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/";
const INDEX_LIMIT: u64 = 4 * 1024 * 1024;
pub const MAX_IMAGE: u64 = 16 * 1024 * 1024;
pub const MAX_SESSION: Duration = Duration::from_secs(4 * 3600);
pub const ABORT: u8 = 0x95;
pub const NO_IMAGE: u8 = 0x98;
pub const INVALID_FIELD: u8 = 0x85;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Identity {
    pub manufacturer: u16,
    pub image_type: u16,
    pub version: u32,
}

// Some clients pause or reboot for longer than the normal block-request window.
fn transfer_idle_timeout(image: Identity, configured: Duration) -> Duration {
    let minimum_seconds = match (image.manufacturer, image.image_type) {
        (0x1209, _) => 3600,    // Robert Bosch GmbH background transfers
        (0x1021, _) => 1800,    // Legrand can take time to resume after the last bytes
        (0x1286, 8199) => 3600, // SONOFF's affected image type
        _ => 0,
    };
    configured.max(Duration::from_secs(minimum_seconds))
}

impl Identity {
    pub fn parse(bytes: &[u8]) -> Option<Self> {
        Some(Self {
            manufacturer: get16(bytes, 0)?,
            image_type: get16(bytes, 2)?,
            version: get32(bytes, 4)?,
        })
    }

    pub fn append(self, out: &mut Vec<u8>) {
        out.extend(self.manufacturer.to_le_bytes());
        out.extend(self.image_type.to_le_bytes());
        out.extend(self.version.to_le_bytes());
    }
}

fn get16(bytes: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?))
}
fn get32(bytes: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Query {
    pub current: Identity,
    pub hardware: Option<u16>,
}

impl Query {
    pub fn parse(body: &[u8]) -> Option<Self> {
        let hardware = match body {
            [0, ..] if body.len() == 9 => None,
            [1, ..] if body.len() == 11 => Some(get16(body, 9)?),
            _ => return None,
        };
        Some(Self {
            current: Identity::parse(&body[1..])?,
            hardware,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Block {
    pub image: Identity,
    pub offset: u32,
    pub max: u8,
    pub page: Option<(u16, u16)>,
    pub address: Option<[u8; 8]>,
}

impl Block {
    pub fn parse(body: &[u8], page: bool) -> Option<Self> {
        let flags = *body.first()?;
        if flags & !(if page { 1 } else { 3 }) != 0 {
            return None;
        }
        let mut at = 14;
        let page = if page {
            let (size, spacing) = (get16(body, 14)?, get16(body, 16)?);
            if size == 0 || size > 4096 || spacing > 5000 {
                return None;
            }
            at += 4;
            Some((size, spacing))
        } else {
            None
        };
        let address = if flags & 1 != 0 {
            let address = body.get(at..at + 8)?.try_into().ok()?;
            at += 8;
            Some(address)
        } else {
            None
        };
        if flags & 2 != 0 {
            at += 2;
        }
        let max = *body.get(13)?;
        if body.len() != at || max == 0 {
            return None;
        }
        Some(Self {
            image: Identity::parse(body.get(1..)?)?,
            offset: get32(body, 9)?,
            max,
            page,
            address,
        })
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Candidate {
    pub manufacturer_code: u16,
    pub image_type: u16,
    pub file_version: u32,
    pub file_size: u64,
    pub url: String,
    sha512: String,
    model_id: Option<String>,
    #[serde(default)]
    manufacturer_name: Vec<String>,
    min_file_version: Option<u32>,
    max_file_version: Option<u32>,
    hardware_version_min: Option<u16>,
    hardware_version_max: Option<u16>,
    pub release_notes: Option<String>,
    file_name: Option<String>,
}

impl Candidate {
    pub fn identity(&self) -> Identity {
        Identity {
            manufacturer: self.manufacturer_code,
            image_type: self.image_type,
            version: self.file_version,
        }
    }

    pub fn version_label(&self) -> Option<&str> {
        fn dotted_version(label: &str) -> Option<&str> {
            let label = label.trim();
            let label = label.strip_prefix('v').unwrap_or(label);
            (label.len() <= 24
                && label.contains('.')
                && label
                    .split('.')
                    .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_digit())))
            .then_some(label)
        }

        if let Some(version) = self.release_notes.as_deref().and_then(|notes| {
            notes
                .lines()
                .find_map(|line| dotted_version(line.trim().strip_prefix("Version:")?))
        }) {
            return Some(version);
        }
        if self.manufacturer_code == 4742 {
            let name = self.file_name.as_deref()?.strip_suffix(".ota")?;
            let (_, label) = name.rsplit_once("_v").or_else(|| name.rsplit_once("-v"))?;
            return dotted_version(label);
        }
        None
    }

    fn applies(&self, query: Query, model: Option<&str>, manufacturer: Option<&str>) -> bool {
        let current = query.current;
        self.manufacturer_code == current.manufacturer
            && self.image_type == current.image_type
            && current.version < self.file_version
            && self.model_id.as_deref().is_none_or(|id| Some(id) == model)
            && (self.manufacturer_name.is_empty()
                || manufacturer
                    .is_some_and(|name| self.manufacturer_name.iter().any(|v| v == name)))
            && self.min_file_version.is_none_or(|v| current.version >= v)
            && self.max_file_version.is_none_or(|v| current.version <= v)
            && bounds_match(
                query.hardware,
                self.hardware_version_min,
                self.hardware_version_max,
            )
            && (56..=MAX_IMAGE).contains(&self.file_size)
            && self.url.strip_prefix(IMAGE_ROOT).is_some_and(|path| {
                !path.is_empty()
                    && !path
                        .split('/')
                        .any(|part| part.is_empty() || matches!(part, "." | ".."))
                    && !path
                        .bytes()
                        .any(|b| b.is_ascii_control() || b"#?\\".contains(&b))
            })
            && self.sha512.len() == 128
            && self.sha512.bytes().all(|b| b.is_ascii_hexdigit())
    }

    fn specificity(&self) -> u8 {
        u8::from(self.model_id.is_some()) + u8::from(!self.manufacturer_name.is_empty())
    }
}

fn bounds_match(hardware: Option<u16>, low: Option<u16>, high: Option<u16>) -> bool {
    (low.is_none() && high.is_none())
        || hardware
            .is_some_and(|v| low.is_none_or(|low| v >= low) && high.is_none_or(|high| v <= high))
}

struct Select<'a> {
    query: Query,
    model: Option<&'a str>,
    manufacturer: Option<&'a str>,
}

impl<'de> DeserializeSeed<'de> for Select<'_> {
    type Value = Option<Candidate>;
    fn deserialize<D: de::Deserializer<'de>>(self, d: D) -> Result<Self::Value, D::Error> {
        d.deserialize_seq(self)
    }
}
impl<'de> Visitor<'de> for Select<'_> {
    type Value = Option<Candidate>;
    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a Zigbee OTA index")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut entries: A) -> Result<Self::Value, A::Error> {
        let mut best: Option<Candidate> = None;
        let mut ambiguous = false;
        while let Some(item) = entries.next_element::<Candidate>()? {
            if !item.applies(self.query, self.model, self.manufacturer) {
                continue;
            }
            let rank = |item: &Candidate| (item.specificity(), item.file_version);
            match best.as_ref().map(|prior| rank(&item).cmp(&rank(prior))) {
                None | Some(std::cmp::Ordering::Greater) => {
                    best = Some(item);
                    ambiguous = false;
                }
                Some(std::cmp::Ordering::Equal) => {
                    ambiguous |= best
                        .as_ref()
                        .is_some_and(|prior| prior.sha512 != item.sha512);
                }
                _ => {}
            }
        }
        if ambiguous {
            return Err(de::Error::custom("conflicting OTA images for this device"));
        }
        Ok(best)
    }
}

pub fn find(
    query: Query,
    model: Option<&str>,
    manufacturer: Option<&str>,
) -> Result<Option<Candidate>> {
    crate::catalog_release::curl(INDEX, "25", INDEX_LIMIT, false, |reader| {
        let mut d = serde_json::Deserializer::from_reader(std::io::BufReader::with_capacity(
            4096,
            reader.take(INDEX_LIMIT + 1),
        ));
        let candidate = Select {
            query,
            model,
            manufacturer,
        }
        .deserialize(&mut d)?;
        d.end()?;
        Ok(candidate)
    })
}

pub struct Image {
    file: File,
    pub identity: Identity,
    pub size: u32,
    base: u64,
}

impl Image {
    fn open(
        file: File,
        candidate: &Candidate,
        query: Query,
        ieee: [u8; 8],
        actual: u64,
    ) -> Result<Self> {
        let mut prefix = [0; 8192];
        let scan = usize::try_from(actual.min(prefix.len() as u64))?;
        file.read_exact_at(&mut prefix[..scan], 0)?;
        let base = prefix[..scan]
            .windows(4)
            .position(|magic| magic == [0x1e, 0xf1, 0xee, 0x0b])
            .context("missing Zigbee OTA image magic")? as u64;
        let mut header = [0; 69];
        file.read_exact_at(&mut header[..56], base)?;
        let field = get16(&header, 8).unwrap();
        ensure!(
            get16(&header, 4) == Some(0x0100) && field & !7 == 0,
            "unsupported OTA header"
        );
        let length = 56
            + usize::from(field & 1 != 0)
            + if field & 2 != 0 { 8 } else { 0 }
            + if field & 4 != 0 { 4 } else { 0 };
        ensure!(
            get16(&header, 6) == Some(length as u16),
            "invalid OTA header length"
        );
        file.read_exact_at(&mut header[56..length], base + 56)?;
        let identity = Identity::parse(&header[10..]).unwrap();
        ensure!(
            identity == candidate.identity()
                && identity.version > query.current.version
                && identity.manufacturer == query.current.manufacturer
                && identity.image_type == query.current.image_type,
            "OTA image identity mismatch"
        );
        let size = get32(&header, 52).unwrap();
        ensure!(
            u64::from(size) + base <= actual
                && size as usize >= length + 6
                && (candidate.file_size == actual || candidate.file_size == u64::from(size)),
            "OTA image size mismatch"
        );
        let mut at = 56 + usize::from(field & 1 != 0);
        if field & 2 != 0 {
            ensure!(
                header[at..at + 8] == ieee,
                "OTA image addresses a different device"
            );
            at += 8;
        }
        if field & 4 != 0 {
            ensure!(
                bounds_match(query.hardware, get16(&header, at), get16(&header, at + 2)),
                "OTA hardware version mismatch"
            );
        }
        let mut at = length as u64;
        while at < u64::from(size) {
            let mut tag = [0; 6];
            ensure!(u64::from(size) - at >= 6, "truncated OTA subelement");
            file.read_exact_at(&mut tag, base + at)?;
            at += 6 + u64::from(get32(&tag, 2).unwrap());
            ensure!(at <= u64::from(size), "OTA subelement exceeds image");
        }
        Ok(Self {
            file,
            identity,
            size,
            base,
        })
    }

    pub fn download(
        directory: &Path,
        candidate: &Candidate,
        query: Query,
        ieee: [u8; 8],
        cancel: &std::sync::atomic::AtomicBool,
    ) -> Result<Self> {
        let max_length = (candidate.file_size + 8192).min(MAX_IMAGE);
        let output = std::process::Command::new("df")
            .args(["-kP", "--"])
            .arg(directory)
            .output()
            .context("cannot determine disk space for OTA")?;
        ensure!(
            output.status.success(),
            "cannot determine disk space for OTA"
        );
        let free = std::str::from_utf8(&output.stdout)?
            .lines()
            .last()
            .and_then(|row| row.split_whitespace().nth(3))
            .and_then(|n| n.parse::<u64>().ok())
            .context("invalid OTA disk-space report")?;
        ensure!(
            free >= max_length.div_ceil(1024) + 2048,
            "not enough disk space for OTA"
        );
        let Temp { path } = Temp::create(directory)?;
        // Keep a guard after moving the temporary path out of the creator.
        let guard = Cleanup(path);
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .mode(0o600)
            .open(&guard.0)?;
        std::fs::remove_file(&guard.0)?;
        let bytes = crate::catalog_release::curl_with_cancel(
            &candidate.url,
            "180",
            max_length,
            false,
            Some(cancel),
            |reader| copy_verified(reader, &mut file, &candidate.sha512, max_length, cancel),
        )?;
        file.sync_data()?;
        // The unlinked spool is reclaimed on close, including after a crash.
        Self::open(file, candidate, query, ieee, bytes)
    }

    pub fn offer(&self) -> Vec<u8> {
        let mut data = vec![0];
        self.identity.append(&mut data);
        data.extend(self.size.to_le_bytes());
        data
    }

    pub fn block(
        &self,
        request: Block,
        offset: u32,
        max: usize,
        max_block_size: u8,
    ) -> Result<(Vec<u8>, u32)> {
        ensure!(
            request.image == self.identity && offset < self.size && max > 0,
            "invalid OTA image block"
        );
        let limit = match self.identity.manufacturer {
            4474 | 4405 => 40,
            4129 => 64,
            _ => usize::from(max_block_size),
        };
        let count = usize::from(request.max)
            .min(limit)
            .min(max)
            .min((self.size - offset) as usize);
        let mut data = Vec::with_capacity(14 + count);
        data.push(0);
        self.identity.append(&mut data);
        data.extend(offset.to_le_bytes());
        data.push(count as u8);
        let start = data.len();
        data.resize(start + count, 0);
        self.file
            .read_exact_at(&mut data[start..], self.base + u64::from(offset))?;
        Ok((data, offset + count as u32))
    }
}

fn copy_verified(
    reader: &mut dyn Read,
    writer: &mut dyn Write,
    digest: &str,
    limit: u64,
    cancel: &std::sync::atomic::AtomicBool,
) -> Result<u64> {
    let mut hash = Sha512::new();
    let mut buffer = [0; 8192];
    let mut count = 0;
    loop {
        ensure!(
            !cancel.load(std::sync::atomic::Ordering::Relaxed),
            "OTA cancelled"
        );
        let len = reader.read(&mut buffer)?;
        if len == 0 {
            break;
        }
        count += len as u64;
        ensure!(count <= limit, "OTA image exceeds size limit");
        hash.update(&buffer[..len]);
        writer.write_all(&buffer[..len])?;
    }
    let actual = hash.finalize();
    let valid = digest.len() == 128
        && actual
            .iter()
            .zip(digest.as_bytes().chunks_exact(2))
            .all(|(&byte, pair)| {
                std::str::from_utf8(pair)
                    .ok()
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                    == Some(byte)
            });
    ensure!(valid, "OTA SHA-512 does not match");
    Ok(count)
}

struct Temp {
    path: PathBuf,
}
impl Temp {
    fn create(directory: &Path) -> Result<Self> {
        let mut bytes = [0; 8];
        getrandom::fill(&mut bytes)
            .map_err(|err| anyhow::anyhow!("cannot create OTA temporary path: {err}"))?;
        let nonce = u64::from_ne_bytes(bytes);
        Ok(Self {
            path: directory.join(format!(".ota-{:x}-{nonce:x}.tmp", std::process::id())),
        })
    }
}
struct Cleanup(PathBuf);
impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub struct Active {
    pub ieee: String,
    pub endpoint: u8,
    pub query: Query,
    pub cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub started: Instant,
    pub last_request: Instant,
    pub image: Option<Image>,
    pub sent: u32,
    pub acknowledged: u32,
    pub page_id: u64,
    pub block_task: Option<tokio::task::AbortHandle>,
    pub last_block: Option<Instant>,
    pub last_notice: Option<Instant>,
    pub last_publish: Instant,
    pub offered: bool,
    pub sleepy: bool,
    pub transfer_started: bool,
    pub watchdog: std::sync::Arc<tokio::sync::Notify>,
    pub ended: bool,
}

impl Active {
    pub fn waiting_to_transfer(&self) -> bool {
        self.sleepy && self.image.is_some() && !self.transfer_started
    }

    pub fn deadline(&self, idle_timeout: Duration) -> Option<Instant> {
        if self.waiting_to_transfer() {
            return None;
        }
        let idle_timeout = self.image.as_ref().map_or(idle_timeout, |image| {
            transfer_idle_timeout(image.identity, idle_timeout)
        });
        Some((self.last_request + idle_timeout).min(self.started + MAX_SESSION))
    }

    pub fn offer_for(&mut self, query: Query, now: Instant) -> Option<Vec<u8>> {
        if self.ended
            || self.cancel.load(std::sync::atomic::Ordering::Relaxed)
            || query != self.query
        {
            return None;
        }
        let image = self.image.as_ref()?;
        self.last_request = now;
        self.offered = true;
        Some(image.offer())
    }

    pub fn accept_block(&mut self, request: Block, now: Instant) -> Option<u32> {
        let image = self.image.as_ref()?;
        if !self.offered
            || self.ended
            || self.cancel.load(std::sync::atomic::Ordering::Relaxed)
            || request.image != image.identity
            || request.offset >= image.size
        {
            return None;
        }
        if let Some(task) = self.block_task.take() {
            task.abort();
        }
        if !self.transfer_started {
            self.transfer_started = true;
            if self.sleepy {
                self.started = now;
                self.watchdog.notify_one();
            }
        }
        self.page_id = self.page_id.wrapping_add(1);
        self.last_request = now;
        Some(image.size)
    }

    pub fn acknowledge_block(&mut self, next_offset: u32, now: Instant) {
        self.acknowledged = self.acknowledged.max(next_offset);
        self.last_request = now;
    }

    pub fn received_end(&mut self, identity: Identity, status: u8) -> Option<bool> {
        let image = self.image.as_ref()?;
        if self.ended
            || !self.offered
            || identity != image.identity
            || self.cancel.load(std::sync::atomic::Ordering::Relaxed)
        {
            return None;
        }
        // Some clients request only the required portions of the image. The
        // post-reboot version check, rather than the served offset, confirms installation.
        let complete = status == 0;
        self.ended = complete;
        Some(complete)
    }

    pub fn progress(&self) -> serde_json::Value {
        let size = self.image.as_ref().map_or(0, |v| v.size);
        let speed = f64::from(self.acknowledged) / self.started.elapsed().as_secs_f64().max(1.0);
        if self.waiting_to_transfer() {
            return serde_json::json!({"state":"waiting_for_device", "operation":"start",
                "installed_version":self.query.current.version,
                "latest_version":self.image.as_ref().map(|image| image.identity.version)});
        }
        serde_json::json!({"state":if size==0 {"downloading"} else {"updating"},
            "installed_version":self.query.current.version,"latest_version":self.image.as_ref().map(|v|v.identity.version),
            "progress":if size==0 {0.0} else {f64::from(self.acknowledged)*100.0/f64::from(size)},
            "bytes_per_second":speed,"remaining":(speed>0.0).then(|| (f64::from(size-self.acknowledged)/speed).ceil() as u64)})
    }
}

pub fn upgrade(identity: Identity) -> Vec<u8> {
    let mut out = Vec::with_capacity(16);
    identity.append(&mut out);
    // Relative upgrade time lets clients reboot without a synchronized Zigbee clock.
    out.extend(0u32.to_le_bytes());
    out.extend(1u32.to_le_bytes());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, atomic::AtomicBool};

    fn digest(bytes: &[u8]) -> String {
        Sha512::digest(bytes)
            .iter()
            .map(|n| format!("{n:02x}"))
            .collect()
    }

    fn sample(query: Query, size: u32, hardware: bool) -> Vec<u8> {
        let header = if hardware { 60 } else { 56 };
        let mut data = vec![0; size as usize];
        data[..4].copy_from_slice(&[0x1e, 0xf1, 0xee, 0x0b]);
        data[4..6].copy_from_slice(&0x0100u16.to_le_bytes());
        data[6..8].copy_from_slice(&(header as u16).to_le_bytes());
        data[8] = if hardware { 4 } else { 0 };
        let mut identity = Vec::new();
        Identity {
            version: query.current.version + 1,
            ..query.current
        }
        .append(&mut identity);
        data[10..18].copy_from_slice(&identity);
        data[52..56].copy_from_slice(&size.to_le_bytes());
        if hardware {
            data[56] = 2;
            data[58] = 4;
        }
        data[header + 2..header + 6].copy_from_slice(&(size - header as u32 - 6).to_le_bytes());
        for (i, b) in data[header + 6..].iter_mut().enumerate() {
            *b = (i % 251) as u8;
        }
        data
    }

    fn candidate(query: Query, bytes: &[u8]) -> Candidate {
        serde_json::from_value(serde_json::json!({"manufacturerCode":query.current.manufacturer,"imageType":query.current.image_type,
          "fileVersion":query.current.version+1,"fileSize":bytes.len(),"url":format!("{IMAGE_ROOT}test.ota"),"sha512":digest(bytes)})).unwrap()
    }

    #[test]
    fn readable_versions_use_explicit_release_metadata() {
        let mut image = candidate(query(), &[]);
        image.release_notes = Some("Version: 43.0".into());
        assert_eq!(image.version_label(), Some("43.0"));

        image.release_notes = Some("Compatible with version 1.4.4.".into());
        image.file_name = Some("trvzb_v1.4.9.ota".into());
        assert_eq!(image.version_label(), None);

        image.manufacturer_code = 4742;
        assert_eq!(image.version_label(), Some("1.4.9"));
        image.file_name = Some("standalone.ota".into());
        assert_eq!(image.version_label(), None);
    }

    fn query() -> Query {
        Query {
            current: Identity {
                manufacturer: 0x1234,
                image_type: 0x275,
                version: 0x10001,
            },
            hardware: Some(3),
        }
    }

    fn test_file(bytes: &[u8]) -> File {
        let temp = Cleanup(Temp::create(&std::env::temp_dir()).unwrap().path);
        let mut file = OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&temp.0)
            .unwrap();
        file.write_all(bytes).unwrap();
        file
    }

    #[test]
    fn validates_hash_and_rejects_an_interrupted_download() {
        struct Broken(bool);
        impl Read for Broken {
            fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
                if self.0 {
                    return Err(std::io::Error::new(
                        std::io::ErrorKind::ConnectionReset,
                        "interrupted",
                    ));
                }
                self.0 = true;
                out[0] = 0x7a;
                Ok(1)
            }
        }
        let bytes = sample(query(), 700, false);
        let cancel = AtomicBool::new(false);
        assert_eq!(
            copy_verified(
                &mut bytes.as_slice(),
                &mut std::io::sink(),
                &digest(&bytes),
                800,
                &cancel
            )
            .unwrap(),
            700
        );
        assert!(
            copy_verified(
                &mut bytes.as_slice(),
                &mut std::io::sink(),
                &"0".repeat(128),
                800,
                &cancel
            )
            .is_err()
        );
        assert!(
            copy_verified(
                &mut bytes.as_slice(),
                &mut std::io::sink(),
                &digest(&bytes),
                699,
                &cancel
            )
            .is_err()
        );
        assert!(
            copy_verified(
                &mut Broken(false),
                &mut std::io::sink(),
                &digest(&bytes),
                800,
                &cancel
            )
            .is_err()
        );
        cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(
            copy_verified(
                &mut bytes.as_slice(),
                &mut std::io::sink(),
                &digest(&bytes),
                800,
                &cancel
            )
            .is_err()
        );
    }

    #[test]
    fn validates_version_hardware_and_declared_payload() {
        let query = query();
        let original = sample(query, 700, true);
        let candidate = candidate(query, &original);
        assert!(Image::open(test_file(&original), &candidate, query, [0; 8], 700).is_ok());
        for hardware in [None, Some(1), Some(5)] {
            assert!(
                Image::open(
                    test_file(&original),
                    &candidate,
                    Query { hardware, ..query },
                    [0; 8],
                    700
                )
                .is_err()
            );
        }
        let mut bad = original.clone();
        bad[10] = 0xff;
        assert!(Image::open(test_file(&bad), &candidate, query, [0; 8], 700).is_err());
        let mut bad = original;
        bad[64] = 0xff;
        assert!(Image::open(test_file(&bad), &candidate, query, [0; 8], 700).is_err());
    }

    fn session(now: Instant, query: Query, image: Option<Image>) -> Active {
        Active {
            ieee: "device".into(),
            endpoint: 3,
            query,
            cancel: Arc::new(AtomicBool::new(false)),
            started: now,
            last_request: now,
            image,
            sent: 0,
            acknowledged: 0,
            page_id: 0,
            block_task: None,
            last_block: None,
            last_notice: None,
            last_publish: now,
            offered: false,
            sleepy: false,
            transfer_started: false,
            watchdog: Default::default(),
            ended: false,
        }
    }

    #[test]
    fn sleepy_ota_waits_for_the_first_valid_block_before_starting_the_clock() {
        let now = Instant::now();
        let idle_timeout = Duration::from_secs(600);
        let late = now + MAX_SESSION + idle_timeout;
        let query = query();
        let bytes = sample(query, 134, false);
        let image = Image::open(
            test_file(&bytes),
            &candidate(query, &bytes),
            query,
            [0; 8],
            bytes.len() as u64,
        )
        .unwrap();
        let request = Block {
            image: image.identity,
            offset: 0,
            max: 50,
            page: None,
            address: None,
        };
        let mut active = session(now, query, Some(image));
        assert_eq!(active.deadline(idle_timeout), Some(now + idle_timeout));

        active.sleepy = true;
        assert_eq!(active.progress()["state"], "waiting_for_device");
        assert_eq!(active.progress()["operation"], "start");
        assert_eq!(active.deadline(idle_timeout), None);
        assert!(active.offer_for(query, late).is_some());
        assert_eq!(active.deadline(idle_timeout), None);
        assert!(
            active
                .accept_block(
                    Block {
                        offset: 134,
                        ..request
                    },
                    late
                )
                .is_none()
        );
        assert_eq!(active.deadline(idle_timeout), None);

        assert_eq!(active.accept_block(request, late), Some(134));
        assert_eq!(active.progress()["state"], "updating");
        assert_eq!(active.started, late);
        assert_eq!(active.deadline(idle_timeout), Some(late + idle_timeout));
    }

    #[test]
    fn ota_lifecycle_offer_transfer_retry_upgrade_and_cancel() {
        let now = Instant::now();
        let query = query();
        let bytes = sample(query, 134, false);
        let candidate = candidate(query, &bytes);
        let image = Image::open(
            test_file(&bytes),
            &candidate,
            query,
            [0; 8],
            bytes.len() as u64,
        )
        .unwrap();
        let identity = image.identity;
        let mut active = session(now, query, None);
        assert!(active.offer_for(query, now).is_none());
        assert_eq!(active.progress()["state"], "downloading");
        active.image = Some(image);
        let mut wrong_query = query;
        wrong_query.current.version += 1;
        assert!(active.offer_for(wrong_query, now).is_none());
        let mut request = Block {
            image: identity,
            offset: 0,
            max: 50,
            page: None,
            address: None,
        };
        assert!(active.accept_block(request, now).is_none());
        assert_eq!(active.offer_for(query, now).unwrap()[0], 0);
        assert_eq!(active.progress()["state"], "updating");

        let image = active.image.as_ref().unwrap();
        assert_eq!(image.block(request, 0, 64, 32).unwrap().1, 32);
        assert_eq!(image.block(request, 0, 64, 64).unwrap().1, 50);
        request.offset = 134;
        assert!(active.accept_block(request, now).is_none());
        request.offset = 50;
        assert_eq!(active.accept_block(request, now), Some(134));
        request.offset = 0;
        for (offset, expected) in [(0, 50), (0, 50), (50, 100), (100, 134)] {
            request.offset = offset;
            request.page = (offset == 50).then_some((50, 80));
            assert_eq!(active.accept_block(request, now), Some(134));
            let (_, next) = active
                .image
                .as_ref()
                .unwrap()
                .block(request, offset, 64, 50)
                .unwrap();
            assert_eq!(next, expected);
            active.sent = active.sent.max(next);
            active.acknowledge_block(next, now);
        }
        assert_eq!(active.progress()["progress"], 100.0);
        assert_eq!(active.received_end(query.current, 0), None);
        assert_eq!(active.received_end(identity, 0), Some(true));
        assert!(active.ended);
        assert!(active.offer_for(query, now).is_none());
        assert!(active.accept_block(request, now).is_none());

        active.ended = false;
        active.sent = 50;
        assert_eq!(active.received_end(identity, ABORT), Some(false));
        assert!(!active.ended);
        assert_eq!(active.received_end(identity, 0), Some(true));
        active.ended = false;
        active
            .cancel
            .store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(active.accept_block(request, now).is_none());
        assert!(active.received_end(identity, 0).is_none());
    }

    #[test]
    fn timeout_and_malformed_block_handling() {
        let now = Instant::now();
        let session = session(now, query(), None);
        assert_eq!(
            session.deadline(Duration::from_secs(120)),
            Some(now + Duration::from_secs(120))
        );
        let mut body = vec![0];
        query().current.append(&mut body);
        body.extend(0u32.to_le_bytes());
        body.push(0);
        assert!(Block::parse(&body, false).is_none());
        body[13] = 50;
        assert!(Block::parse(&body, false).is_some());
        assert!(Block::parse(&body, true).is_none());
        body[0] = 0x80;
        assert!(Block::parse(&body, false).is_none());
    }

    #[test]
    fn index_filters_wrong_model_hardware_and_ambiguous_images() {
        let query = query();
        let parse = |rows: serde_json::Value| {
            let json = rows.to_string();
            Select {
                query,
                model: Some("test"),
                manufacturer: Some("expected"),
            }
            .deserialize(&mut serde_json::Deserializer::from_str(&json))
        };
        let raw = serde_json::json!({"manufacturerCode":query.current.manufacturer,"imageType":query.current.image_type,
            "fileVersion":query.current.version+2,"fileSize":100,"url":format!("{IMAGE_ROOT}test.ota"),"sha512":"01".repeat(64)});
        let mut wrong = raw.clone();
        wrong["hardwareVersionMin"] = 99.into();
        let mut conflict = raw.clone();
        conflict["sha512"] = "02".repeat(64).into();
        assert!(parse(serde_json::json!([wrong, raw])).unwrap().is_some());
        assert!(parse(serde_json::json!([raw, conflict])).is_err());
    }

    #[test]
    #[ignore = "invoked by the per-profile OTA parity audit"]
    fn parity_image_selection() -> Result<()> {
        let dir = PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
        #[derive(Deserialize)]
        struct Case {
            model: String,
            manufacturer: Option<String>,
            query: Query,
        }
        let input: Vec<Case> = serde_json::from_reader(File::open(dir.join("ota-queries.json"))?)?;
        let index = std::fs::read(dir.join("ota-index.json"))?;
        let mut selected = Vec::with_capacity(input.len());
        for case in input {
            let candidate = Select {
                query: case.query, model: Some(&case.model), manufacturer: case.manufacturer.as_deref(),
            }.deserialize(&mut serde_json::Deserializer::from_slice(&index))?;
            selected.push(candidate.map(|candidate| candidate.identity()));
        }
        serde_json::to_writer(File::create(dir.join("ota-selected.json"))?, &selected)?;
        Ok(())
    }

    #[test]
    #[ignore = "invoked by differential-ota.mjs"]
    fn differential_ota_fixtures() -> Result<()> {
        use serde_json::json;
        let directory = PathBuf::from(std::env::var("ZHUB_OTA_FIXTURE")?);
        let query = query();
        let data = sample(query, 411, true);
        let candidate = candidate(query, &data);
        let image = Image::open(
            test_file(&data),
            &candidate,
            query,
            [0; 8],
            data.len() as u64,
        )?;
        let mut query_payload = vec![1];
        query.current.append(&mut query_payload);
        query_payload.extend(3u16.to_le_bytes());
        let mut result = Vec::new();
        for (offset, page_offset, page_size, max) in [
            (0, 0, 0usize, 70),
            (50, 0, 0, 17),
            (50, 0, 0, 17),
            (75, 0, 0, 50),
            (400, 0, 0, 50),
            (48, 0, 113, 50),
            (48, 50, 113, 50),
            (48, 100, 113, 50),
        ] {
            let mut raw = vec![0];
            image.identity.append(&mut raw);
            raw.extend(u32::to_le_bytes(offset));
            raw.push(max);
            if page_size > 0 {
                raw.extend(u16::to_le_bytes(page_size as u16));
                raw.extend(100u16.to_le_bytes());
            }
            let request =
                Block::parse(&raw, page_size > 0).context("invalid synthetic block request")?;
            let limit = if page_size == 0 { 50 } else { page_size - page_offset };
            let (payload, next) = image.block(request, offset + page_offset as u32, limit, 50)?;
            result.push(json!({
                "offset":offset,"pageOffset":page_offset,"pageSize":page_size,"max":max,
                "request":raw,"response":payload,"next":next
            }));
        }
        let invalid = Block {
            image: query.current,
            offset: 0,
            max: 50,
            page: None,
            address: None,
        };
        assert!(image.block(invalid, 0, 50, 50).is_err());
        let valid = Block {
            image: image.identity,
            ..invalid
        };
        assert!(image.block(valid, data.len() as u32, 50, 50).is_err());
        let mut active = session(Instant::now(), query, Some(image));
        let now = active.started;
        assert!(active.offer_for(query, now).is_some());
        assert_eq!(active.accept_block(valid, now), Some(data.len() as u32));
        let (_, lost_next) = active.image.as_ref().unwrap().block(valid, 0, 50, 50)?;
        active.sent = lost_next;
        let after_loss = active.acknowledged;
        let (_, retry_next) = active.image.as_ref().unwrap().block(valid, 0, 50, 50)?;
        active.acknowledge_block(retry_next, now);
        let after_retry = active.acknowledged;
        active.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
        assert!(active.accept_block(valid, now).is_none());
        let image = active.image.as_ref().unwrap();
        let mut vendors = Vec::new();
        for (manufacturer, image_type, label) in [
            (4299, 1, "Philips"),
            (0x100b, 0x0114, "Signify Hue"),
            (4476, 1, "IKEA"),
            (4454, 1, "Innr"),
            (4417, 54179, "Tuya soil"),
            (4742, 1, "SONOFF standard"),
            (4742, 8199, "SONOFF image 8199"),
            (4474, 1, "Insta"),
            (4405, 1, "Dresden"),
            (4129, 1, "Legrand"),
            (4617, 1, "Bosch"),
        ] {
            let mut vendor_query = query;
            vendor_query.current.manufacturer = manufacturer;
            vendor_query.current.image_type = image_type;
            let bytes = sample(vendor_query, 411, true);
            let image = Image::open(
                test_file(&bytes),
                &self::candidate(vendor_query, &bytes),
                vendor_query,
                [0; 8],
                bytes.len() as u64,
            )?;
            let (payload, next) = image.block(
                Block { image: image.identity, max: 64, ..valid },
                0, 64, 50,
            )?;
            let filename = format!("{manufacturer}-{image_type}.ota");
            std::fs::write(directory.join(&filename), bytes)?;
            let active = session(now, vendor_query, Some(image));
            let deadline = active.deadline(Duration::from_secs(600)).context("missing OTA deadline")?;
            let request_timeout = deadline.duration_since(now).as_millis();
            vendors.push(json!({"label":label,"filename":filename,"response":payload,"next":next,
                "requestTimeout":request_timeout}));
        }
        std::fs::write(directory.join("image.ota"), data)?;
        serde_json::to_writer(
            File::create(directory.join("results.json"))?,
            &json!({
                "notify":[0,100],"query":query_payload,"identity":query,
                "offer":image.offer(),"blocks":result,"end":upgrade(image.identity),
                "afterLostAck":after_loss,"afterRetriedAck":after_retry,"abort":[ABORT],"vendors":vendors
            }),
        )?;
        Ok(())
    }

    #[test]
    #[ignore = "requires access to the public OTA index and image"]
    fn official_index_and_image_smoke() -> Result<()> {
        let query = Query {
            current: Identity {
                manufacturer: 4636,
                image_type: 5129,
                version: 21,
            },
            hardware: None,
        };
        let candidate = find(query, None, None)?.context("expected OTA test image")?;
        let image = Image::download(
            &std::env::temp_dir(),
            &candidate,
            query,
            [0; 8],
            &AtomicBool::new(false),
        )?;
        let request = Block {
            image: image.identity,
            offset: 0,
            max: 50,
            page: None,
            address: None,
        };
        let (bytes, end) = image.block(request, 0, 50, 50)?;
        assert_eq!(&bytes[14..18], &[0x1e, 0xf1, 0xee, 0x0b]);
        println!(
            "verified {} ({} bytes); first block {} bytes",
            image.identity.version, image.size, end
        );
        Ok(())
    }

    #[test]
    #[ignore = "optional streamed memory benchmark"]
    fn ota_stream_benchmark() -> Result<()> {
        let size = 8 * 1024 * 1024u64;
        let mut hash = Sha512::new();
        for _ in 0..size / 8192 {
            hash.update([0u8; 8192]);
        }
        let digest: String = hash.finalize().iter().map(|n| format!("{n:02x}")).collect();
        let mut writer = test_file(&[]);
        let print_memory = |phase| {
            if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
                for line in status
                    .lines()
                    .filter(|line| line.starts_with("VmHWM:") || line.starts_with("VmRSS:"))
                {
                    println!("{phase} {line}");
                }
            }
        };
        print_memory("before");
        assert_eq!(
            copy_verified(
                &mut std::io::repeat(0).take(size),
                &mut writer,
                &digest,
                size,
                &AtomicBool::new(false)
            )?,
            size
        );
        print_memory("after");
        Ok(())
    }
}
