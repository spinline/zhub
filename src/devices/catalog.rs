//! Data-only device profiles. Tuya datapoints and ZCL attributes use the same
//! feature handling as Rust definitions.

use std::collections::{BTreeSet, VecDeque};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read, Seek, SeekFrom};
use std::path::Path;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, OnceLock};
use sha2::{Digest, Sha256};

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::{Card, Conv, Definition, Feature, Kind, Place, Report, Source, TimeBase, Write, Shared, EnumLabels, NumericPreset, Presets};
use crate::store::Device;
use crate::tuya::dp_type;
use crate::zcl::{cluster, types};

const BUNDLED: &str = include_str!("../../profiles/default.json");
const FILE_NAME: &str = "device-profiles.json";
const LEGACY_TUYA_DIGESTS: &str = include_str!("../../profiles/legacy-tuya-digests.txt");
const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
static BUNDLED_CATALOG: OnceLock<Catalog> = OnceLock::new();
static LOCAL_CATALOG: OnceLock<LocalCatalog> = OnceLock::new();
// Standalone unit tests read a compiler-generated sample from disk.
// Differential runs replace it with the supplied complete release catalog.
#[cfg(test)]
static GENERATED: std::sync::LazyLock<std::sync::RwLock<Option<Arc<Catalog>>>> =
    std::sync::LazyLock::new(|| {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/automatic.zpc");
        let catalog = Catalog::packed(&path, true).unwrap();
        std::sync::RwLock::new(Some(Arc::new(catalog)))
    });
#[cfg(not(test))]
static GENERATED: std::sync::RwLock<Option<Arc<Catalog>>> = std::sync::RwLock::new(None);
pub const PACKED_FILE: &str = "device-catalog.zpc";
const PREVIOUS_FILE: &str = "device-catalog.previous";
pub static UPDATE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
pub const MAX_PACKED_BYTES: u64 = 64 * 1024 * 1024;
const MAGIC: &[u8; 8] = b"ZHUBPC01";
const RECORD_SIZE: u64 = 20;
const CACHE_CAPACITY: usize = 32;
const NEGATIVE_CAPACITY: usize = 64;
type MissingFingerprint = (Option<Box<str>>, Option<Box<str>>);
const MAX_PROFILE_BYTES: usize = 256 * 1024;

pub(super) struct Catalog {
    source: CatalogSource,
    index: Index,
    cache: Mutex<VecDeque<(u64, Arc<LoadedProfile>)>>,
    missing: Mutex<VecDeque<MissingFingerprint>>,
}

struct LocalCatalog {
    catalog: Catalog,
    stock: Box<[(String, String)]>,
}

impl LocalCatalog {
    fn open(path: &Path) -> Result<Self> {
        let mut stock = Vec::new();
        let catalog = Catalog::disk(path, |model, manufacturer, raw| {
            let Some(manufacturer) = manufacturer else { return Ok(()); };
            let mut value: serde_json::Value = serde_json::from_slice(raw)?;
            value.sort_all_objects();
            let digest: String = Sha256::digest(serde_json::to_vec(&value)?).iter()
                .map(|byte| format!("{byte:02x}")).collect();
            if LEGACY_TUYA_DIGESTS.lines().any(|known| known == digest) {
                stock.push((model.to_owned(), manufacturer.to_owned()));
            }
            Ok(())
        })?;
        stock.sort_unstable();
        Ok(Self { catalog, stock: stock.into_boxed_slice() })
    }

    fn overrides(&self) -> usize {
        self.catalog.index.len() - self.stock.len()
    }

    fn resolve(&self, device: &Device, generated: impl FnOnce() -> Option<Arc<Catalog>>)
        -> Option<(&'static str, Arc<LoadedProfile>)>
    {
        if let (Some(model), Some(vendor)) = (device.model.as_deref(), device.manufacturer.as_deref())
            && self.stock.binary_search_by(|(m, v)| (m.as_str(), v.as_str()).cmp(&(model, vendor))).is_ok()
        {
            // Require the exact counterpart. Older/offline catalogs and catalog
            // rollback can leave only the stock profile in the legacy file.
            if let Some(catalog) = generated() {
                match catalog.lookup(Some(model), Some(vendor)) {
                    Ok(Some(profile)) => return Some(("generated", profile)),
                    Ok(None) => {}
                    Err(error) => tracing::warn!("Cannot look up merged Tuya profile: {error:#}"),
                }
            }
            return self.catalog.profile(device, false).map(|profile| ("legacy_tuya", profile));
        }
        self.catalog.profile(device, false).map(|profile| ("local", profile))
    }
}

enum Index {
    Legacy(Box<[Record]>),
    Packed { start: u64, count: usize, metadata: Metadata },
}

#[derive(serde::Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    version: String,
    source_commit: String,
    license: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compatibility: Option<Compatibility>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compiler_revision: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Compatibility {
    schema_version: u8,
    minimum_zhub_version: String,
    required_capabilities: Vec<String>,
}

impl Compatibility {
    pub(crate) fn check(&self) -> Result<()> {
        let version = |text: &str| {
            let mut parts = text.split('.');
            let parsed = [parts.next()?.parse::<u32>().ok()?, parts.next()?.parse().ok()?,
                parts.next()?.parse().ok()?];
            if parts.next().is_some() { return None; }
            Some(parsed)
        };
        ensure!(self.schema_version == 2, "unsupported catalog schema");
        let minimum = version(&self.minimum_zhub_version).context("invalid minimum Zhub version")?;
        ensure!(minimum <= version(env!("CARGO_PKG_VERSION")).expect("numeric Zhub version"),
            "catalog requires Zhub {}", self.minimum_zhub_version);
        ensure!(self.required_capabilities.iter().all(|capability| matches!(capability.as_str(), "declarative_encode_v1" | "attribute_endpoints_v1" | "electricity_meter_v1" | "ias_zone_v1" | "legacy_ias_zone_v1" | "scaled_meter_reporting_v1" | "relay_bank_v1" | "remote_on_off_v1" | "standard_color_v1" | "zigbee_ota_v1" | "ikea_light_v1" | "ikea_via_color_v1" | "philips_light_v1" | "physical_color_temp_range_v1" | "float_measurements_v1" | "legacy_tuya_sensors_v1" | "legacy_tuya_relay_v1" | "tuya_inching_reports_v1" | "tuya_scene_inching_v1" | "tuya_switch_setup_v1" | "tuya_startup_read_v1" | "tuya_scene_v1" | "tuya_relay_countdown_v1" | "legacy_measurements_v1" | "hidden_tuya_datapoints_v1" | "tuya_report_only_state_v1" | "tuya_numeric_presets_v1" | "tuya_strict_binary_lookup_v1")),
            "catalog requires an unsupported capability");
        Ok(())
    }
}

impl Index {
    fn len(&self) -> usize {
        match self {
            Self::Legacy(entries) => entries.len(),
            Self::Packed { count, .. } => *count,
        }
    }
}

enum CatalogSource {
    Embedded(&'static [u8]),
    Disk(Mutex<File>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Record {
    hash: u64,
    offset: u64,
    size: u32,
}

struct LoadedProfile {
    model: Option<Shared<str>>,
    manufacturer: Option<Shared<str>>,
    definition: Shared<Definition>,
    legacy_valve: Option<Shared<Definition>>,
    display_model: Option<Shared<str>>,
    revision: [u8; 32],
    query_on_announce: bool,
    tuya_switch_channels: u8,
    tuya_startup_read: bool,
    countdown_state_set: bool,
    inching_channels: u8,
    legacy_tuya: Option<LegacyTuya>,
    tuya_state_report_only: bool,
    skip_default_response: bool,
    ota: Option<bool>,
    ikea_off_transition: bool,
    ikea_unfreeze: bool,
    ikea_via_color: bool,
    ikea_restore_on_announce: bool,
    tuya_endpoint: Option<u8>,
    mqtt_on_off: Vec<Shared<str>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    model: String,
    manufacturer: Option<String>,
    vendor: Option<String>,
    name: Option<String>,
    display_model: Option<String>,
    description: String,
    card: Card,
    #[serde(default = "yes")]
    tuya_time_since_2000: bool,
    #[serde(default)]
    query_on_announce: bool,
    #[serde(default)]
    tuya_switch_channels: u8,
    #[serde(default)]
    tuya_startup_read: bool,
    #[serde(default)]
    countdown_state_set: bool,
    #[serde(default)]
    tuya_inching_reports: bool,
    #[serde(default)]
    legacy_tuya_sensor: bool,
    #[serde(default)]
    legacy_tuya_relay: bool,
    #[serde(default)]
    tuya_state_report_only: bool,
    #[serde(default)]
    skip_default_response: bool,
    ota: Option<bool>,
    #[serde(default)]
    ikea_off_transition: bool,
    #[serde(default)]
    ikea_unfreeze: bool,
    #[serde(default)]
    ikea_via_color: bool,
    #[serde(default)]
    ikea_restore_on_announce: bool,
    tuya_endpoint: Option<u8>,
    #[serde(default)]
    binds: Vec<u16>,
    #[serde(default)]
    time_base: TimeBase,
    #[serde(default)]
    identify: bool,
    #[serde(default)]
    extends: Vec<super::native_extend::NativeExtend>,
    #[serde(default)]
    features: Vec<Field>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Field {
    key: String,
    label: String,
    #[serde(default)]
    description: String,
    place: Place,
    dp: Option<u8>,
    zcl: Option<ZclAttribute>,
    #[serde(default)]
    writable: bool,
    #[serde(default)]
    mqtt_on_off: bool,
    #[serde(default)]
    presets: Vec<NumericPreset>,
    kind: FieldKind,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZclAttribute {
    cluster: u16,
    attribute: u16,
    data_type: u8,
    endpoint: Option<u8>,
    report: Option<Report>,
    manufacturer: Option<u16>,
    #[serde(default)]
    on_off_command: bool,
    #[serde(default)]
    report_only: bool,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
enum FieldKind {
    Number {
        unit: String,
        #[serde(default = "one")]
        divisor: f64,
        invalid: Option<i64>,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
        range_keys: Option<[String; 2]>,
    },
    Binary {
        wire: Option<DiscreteWire>,
        on: u8,
        off: u8,
        #[serde(default)]
        strict: bool,
    },
    Enum {
        wire: Option<DiscreteWire>,
        options: Vec<EnumOption>,
    },
    Bitmap,
    Transform {
        unit: String,
        operations: Vec<super::transform::Operation>,
        encode: Option<Vec<super::transform::EncodeOperation>>,
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
        #[serde(default)]
        bitmap: bool,
    },
    Illuminance,
    Text,
    BatteryHalfPercent,
    Bit {
        bit: u8,
    },
    BitMask {
        mask: u32,
    },
    WeeklySchedule {
        min: f64,
        max: f64,
        step: f64,
        max_transitions: u8,
    },
    Schedule {
        min: f64,
        max: f64,
        step: f64,
        divisor: f64,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
enum DiscreteWire {
    Bool,
    Enum,
    Number,
}

impl DiscreteWire {
    fn ty(self) -> u8 {
        match self {
            Self::Bool => dp_type::BOOL,
            Self::Enum => dp_type::ENUM,
            Self::Number => dp_type::VALUE,
        }
    }

    fn accepts(self, value: u8) -> bool {
        !matches!(self, Self::Bool) || value <= 1
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct EnumOption {
    raw: u8,
    value: String,
}

const fn one() -> f64 {
    1.0
}
const fn yes() -> bool {
    true
}

impl Profile {
    fn validate(&self) -> Result<()> {
        let profile = self;
            ensure!(
                !profile.model.trim().is_empty()
                    && profile
                        .manufacturer
                        .as_ref()
                        .is_none_or(|value| !value.trim().is_empty())
                    && profile
                        .vendor
                        .as_ref()
                        .is_none_or(|value| !value.trim().is_empty())
                    && profile
                        .name
                        .as_ref()
                        .is_none_or(|value| !value.trim().is_empty())
                    && (profile.identify || !profile.features.is_empty() || !profile.extends.is_empty()),
                "incomplete device profile"
            );
            ensure!(
                profile.manufacturer.is_some()
                    || (profile.vendor.is_some()
                        && profile.features.iter().all(|feature| feature.dp.is_none())),
                "a model-only profile must declare its vendor and cannot use Tuya datapoints: {}",
                profile.model
            );
            ensure!(
                profile
                    .tuya_endpoint
                    .is_none_or(|ep| (1..=240).contains(&ep)),
                "invalid Tuya endpoint for {}",
                profile.model
            );
            let mut keys = BTreeSet::new();
            if profile.identify { keys.insert("identify"); }
            let mut datapoints = BTreeSet::new();
            let mut attributes = BTreeSet::new();
            ensure!(!profile.legacy_tuya_sensor || (!profile.query_on_announce
                && profile.features.iter().all(|field| field.dp.is_some() && !field.writable)),
                "legacy Tuya sensor profiles require passive datapoints");
            if profile.legacy_tuya_relay {
                let n = profile.features.len();
                ensure!(profile.card == Card::Outlet && (1..=4).contains(&n)
                    && profile.tuya_endpoint == Some(1) && profile.tuya_state_report_only == (n == 1)
                    && !profile.query_on_announce && profile.binds.is_empty() && profile.extends.is_empty()
                    && profile.features.iter().enumerate().all(|(i, f)| {
                        f.dp == Some(i as u8 + 1) && f.writable &&
                        f.key == if n == 1 { "on".to_string() } else { format!("state_l{}", i+1) } &&
                        matches!(f.kind, FieldKind::Binary {wire:Some(DiscreteWire::Bool), on:1, off:0, ..})
                    }), "invalid legacy Tuya relay layout");
            }
            ensure!(!profile.tuya_state_report_only || (profile.card == Card::Outlet &&
                profile.features.iter().any(|field| field.key == "on" && field.writable && field.dp.is_some() &&
                    matches!(field.kind, FieldKind::Binary {wire:Some(DiscreteWire::Bool), ..}))),
                "report-only Tuya state requires a writable Boolean relay datapoint");
            for feature in &profile.features {
                ensure!(
                    !feature.key.is_empty()
                        && feature
                            .key
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'_'),
                    "invalid feature key {}",
                    feature.key
                );
                ensure!(
                    keys.insert(feature.key.as_str())
                        && feature.dp.is_none_or(|dp| datapoints.insert(dp) || profile.legacy_tuya_sensor)
                        && feature
                            .zcl
                            .as_ref()
                            .is_none_or(|zcl| attributes.insert((zcl.cluster, zcl.attribute, zcl.manufacturer, zcl.endpoint))),
                    "duplicate feature, datapoint or attribute in {}: {}",
                    profile.model,
                    feature.key
                );
                feature
                    .validate()
                    .with_context(|| format!("{}: {}", profile.model, feature.key))?;
            }
            let mut native = Vec::new();
            let mut native_attrs = BTreeSet::new();
            ensure!(profile.extends.iter().filter(|module| matches!(module, super::native_extend::NativeExtend::IasZone { .. })).count() <= 1,
                "only one native IAS zone module is supported per profile");
            ensure!(!profile.tuya_inching_reports || ((1..=6).contains(&profile.inching_channels())
                && !profile.features.iter().any(|f| f.key == "inching_control_set" ||
                    f.zcl.as_ref().is_some_and(|z| z.cluster == 0xe000 && z.attribute == 0xd003))),
                "invalid Tuya inching report mapping");
            ensure!(!profile.tuya_startup_read || (profile.tuya_switch_channels == 1 &&
                matches!(profile.extends.as_slice(), [super::native_extend::NativeExtend::OnOff { report: None, .. }]) &&
                profile.features.iter().any(|f| f.zcl.as_ref().is_some_and(|z| z.endpoint == Some(1) &&
                    z.cluster == 6 && z.attribute == 0x8002 && z.data_type == 0x30 &&
                    z.manufacturer.is_none() && !z.report_only && z.report.is_none()))), "invalid Tuya startup read");
            ensure!(!profile.countdown_state_set || (profile.tuya_switch_channels == 1 &&
                matches!(profile.extends.as_slice(), [super::native_extend::NativeExtend::OnOff { tuya_countdown: true, .. }])),
                "invalid Tuya countdown access");
            if profile.tuya_switch_channels != 0 {
                use super::native_extend::NativeExtend;
                let count = profile.tuya_switch_channels;
                ensure!(profile.manufacturer.is_some() && count <= 12 && match profile.extends.as_slice() {
                    [NativeExtend::OnOff { .. }] => count == 1,
                    [NativeExtend::RelayBank { endpoints, .. }] => count > 1 && endpoints.len() == count as usize
                        && (1..=count).all(|id| endpoints.get(&format!("l{id}")) == Some(&id)),
                    _ => false,
                }, "invalid Tuya switch topology");
            }
            for extension in &profile.extends {
                extension.validate()?;
                extension.append(&mut native);
            }
            for feature in &native {
                ensure!(keys.insert(feature.key.as_str()), "duplicate native feature {}", feature.key);
                if let Source::Attr { cluster, attr, manufacturer, report, ref conv, .. } = feature.source {
                    let key = (cluster, attr, manufacturer, feature.endpoint);
                    let shared_ias = cluster == crate::zcl::cluster::IAS_ZONE && attr == 2
                        && matches!(conv, Conv::Bit(_) | Conv::InvertedBit(_) | Conv::IasNotificationBit { .. });
                    ensure!(!attributes.contains(&key) && (native_attrs.insert(key) || shared_ias),
                        "duplicate native attribute for {}", feature.key);
                    ensure!(report.is_none_or(|report| report.min <= report.max), "invalid native reporting for {}", feature.key);
                }
            }
            attributes.extend(native_attrs);
            for &(cluster, attr, manufacturer, endpoint) in &attributes {
                ensure!(endpoint.is_none() || !attributes.contains(&(cluster, attr, manufacturer, None)),
                    "explicit endpoint overlaps default endpoint for attribute {attr:#x}");
            }
            for feature in &profile.features {
                if let FieldKind::Number {
                    range_keys: Some(pair),
                    ..
                } = &feature.kind
                {
                    ensure!(
                        pair.iter().all(|key| keys.contains(key.as_str())),
                        "invalid range keys for {}",
                        feature.key
                    );
                }
            }
        Ok(())
    }

    // Scene switches use their own binding plan. Only reuse the report
    // decoder, without enabling the ordinary switch setup or a writer.
    fn inching_channels(&self) -> u8 {
        use super::native_extend::NativeExtend;
        if !self.tuya_inching_reports { return 0; }
        if self.tuya_switch_channels != 0 { return self.tuya_switch_channels; }
        if self.manufacturer.is_none() { return 0; }
        match self.extends.as_slice() {
            [NativeExtend::OnOff { tuya_countdown: true, .. }, NativeExtend::RemoteOnOff(remote)]
                if remote.tuya_scene() => 1,
            [NativeExtend::RelayBank { endpoints, tuya_countdown: true, .. }, NativeExtend::RemoteOnOff(remote)]
                if remote.tuya_scene() && (2..=6).contains(&endpoints.len()) &&
                    (1..=endpoints.len() as u8).all(|id| endpoints.get(&format!("l{id}")) == Some(&id)) =>
                endpoints.len() as u8,
            _ => 0,
        }
    }

    fn compile(self) -> LoadedProfile {
        let inching_channels = self.inching_channels();
        let mut mqtt_on_off: Vec<_> = self.features.iter().filter(|field| field.mqtt_on_off)
            .map(|field| Shared::owned(field.key.clone())).collect();
        let mut features: Vec<_> = self.features.into_iter().map(Field::compile).collect();
        if self.identify { features.push(super::common::IDENTIFY.clone()); }
        for extension in &self.extends { extension.append(&mut features); }
        mqtt_on_off.extend(features.iter().filter(|feature| feature.endpoint.is_some()
            && matches!(feature.source, Source::Attr { write: Write::OnOff, .. }))
            .map(|feature| feature.key.clone()));
        let definition = Definition {
            fingerprint: &[],
            vendor: self.vendor.map_or(Shared::Static("Tuya"), Shared::owned),
            description: Shared::owned(self.description),
            name: self.name.map(Shared::owned),
            card: self.card,
            features: Shared::Owned(features.into()),
            binds: Shared::Owned(self.binds.into()),
            time_base: self.time_base,
            tuya_time_since_2000: self.tuya_time_since_2000,
        };
        // Firmware is per device, while the catalog cache is per fingerprint.
        let legacy_valve = (self.model == "TRVZB" && definition.vendor == "SONOFF"
            && definition.features.iter().any(|f| f.key == "screen_orientation")).then(|| {
            let features: Vec<_> = definition.features.iter()
                .filter(|f| f.key != "screen_orientation").cloned().collect();
            Shared::Owned(Arc::new(Definition {
                features: Shared::Owned(features.into()),
                ..definition.clone()
            }))
        });
        LoadedProfile {
            legacy_valve,
            model: None,
            manufacturer: None,
            revision: [0; 32],
            display_model: self.display_model.map(Shared::owned),
            definition: Shared::Owned(Arc::new(definition)),
            query_on_announce: self.query_on_announce,
            tuya_switch_channels: self.tuya_switch_channels,
            tuya_startup_read: self.tuya_startup_read,
            countdown_state_set: self.countdown_state_set,
            inching_channels,
            legacy_tuya: if self.legacy_tuya_relay { Some(LegacyTuya::Relay) }
                else if self.legacy_tuya_sensor { Some(LegacyTuya::Sensor) } else { None },
            tuya_state_report_only: self.tuya_state_report_only,
            skip_default_response: self.skip_default_response,
            ota: self.ota,
            ikea_off_transition: self.ikea_off_transition,
            ikea_unfreeze: self.ikea_unfreeze,
            ikea_via_color: self.ikea_via_color,
            ikea_restore_on_announce: self.ikea_restore_on_announce,
            tuya_endpoint: self.tuya_endpoint,
            mqtt_on_off,
        }
    }
}

impl Field {
    fn validate(&self) -> Result<()> {
        ensure!(!self.label.trim().is_empty(), "missing label");
        let weekly_schedule = matches!(self.kind, FieldKind::WeeklySchedule { .. });
        ensure!(
            usize::from(self.dp.is_some())
                + usize::from(self.zcl.is_some())
                + usize::from(weekly_schedule)
                == 1,
            "expected one datapoint, ZCL attribute or weekly schedule"
        );
        if let Some(zcl) = &self.zcl {
            ensure!(zcl.endpoint.is_none_or(|endpoint| (1..=240).contains(&endpoint)), "invalid ZCL endpoint");
            ensure!(!zcl.on_off_command || zcl.endpoint.is_none(), "endpoint-specific light commands require a native command mapping");
            ensure!(!zcl.report_only || !self.writable && zcl.report.is_none(),
                "passively reported attributes cannot be written or configure reporting");
            ensure!(
                matches!(
                    self.kind,
                    FieldKind::Number { .. }
                        | FieldKind::BatteryHalfPercent
                        | FieldKind::Enum { .. }
                        | FieldKind::Binary { .. }
                        | FieldKind::Bit { .. }
                        | FieldKind::BitMask { .. }
                        | FieldKind::Illuminance
                        | FieldKind::Transform { .. }
                ) && matches!(
                    zcl.data_type,
                    types::UINT8
                        | types::UINT16
                        | types::INT16
                        | types::UINT32
                        | types::INT8
                        | types::BOOL
                        | types::ENUM8
                        | types::BITMAP8
                        | types::BITMAP16
                        | types::BITMAP32
                        | types::FLOAT32
                ),
                "unsupported ZCL field type"
            );
            if zcl.data_type == types::FLOAT32 {
                ensure!(!self.writable && matches!(self.kind, FieldKind::Number { invalid: None, .. }),
                    "float cluster attributes must be read-only numeric measurements");
                ensure!(zcl.report.is_none_or(|report| crate::zcl::valid_reportable_change(zcl.data_type, report.change)),
                    "invalid float reporting threshold");
            }
            ensure!(
                !zcl.on_off_command || (self.writable && self.key == "on" && zcl.cluster == 6 && zcl.attribute == 0
                    && zcl.data_type == types::BOOL && zcl.manufacturer.is_none()
                    && matches!(self.kind, FieldKind::Binary { on: 1, off: 0, .. })),
                "invalid native On/Off command mapping"
            );
            ensure!(
                zcl.report.is_none_or(|report| report.min <= report.max),
                "invalid reporting interval"
            );
        }
        ensure!(
            !self.mqtt_on_off || matches!(self.kind, FieldKind::Binary { .. }),
            "MQTT on/off requires a binary field"
        );
        if !self.presets.is_empty() {
            let FieldKind::Number { min: Some(min), max: Some(max), divisor, invalid, step, range_keys: None, .. } = &self.kind else {
                anyhow::bail!("presets require a bounded numeric field");
            };
            ensure!(self.dp.is_some() && self.writable && self.presets.len() <= 16, "invalid Tuya numeric preset list");
            let mut names = BTreeSet::new();
            for preset in &self.presets {
                let raw = preset.value * divisor;
                let on_step = step.is_none_or(|step| {
                    let steps = (preset.value - min) / step;
                    (steps - steps.round()).abs() < 1e-7
                });
                ensure!(!preset.name.is_empty() && preset.name.len() <= 64 && preset.description.len() <= 512 &&
                    names.insert(&preset.name) && (*min..=*max).contains(&preset.value) && on_step &&
                    (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&raw) &&
                    (raw - raw.round()).abs() < 1e-7 && *invalid != Some(raw.round() as i64), "invalid Tuya numeric preset");
            }
        }
        match &self.kind {
            FieldKind::Number {
                divisor,
                min,
                max,
                step,
                ..
            } => {
                ensure!(*divisor > 0.0, "divisor must be positive");
                ensure!(
                    !min.zip(*max).is_some_and(|(low, high)| low > high),
                    "invalid range"
                );
                ensure!(
                    !step.is_some_and(|value| value <= 0.0),
                    "step must be positive"
                );
            }
            FieldKind::Binary { wire, on, off, strict } => {
                ensure!(
                    wire.is_some() == self.dp.is_some()
                        && on != off
                        && wire.is_none_or(|wire| wire.accepts(*on) && wire.accepts(*off)),
                    "invalid binary values"
                );
                ensure!(!strict || matches!(wire, Some(DiscreteWire::Enum | DiscreteWire::Number))
                    || self.zcl.as_ref().is_some_and(|z| z.data_type == types::ENUM8 &&
                        u8::try_from(*on).is_ok() && u8::try_from(*off).is_ok()),
                    "strict binary lookup requires a ZCL enum8 or Tuya enum or numeric datapoint");
            }
            FieldKind::Enum { wire, options } => {
                ensure!(!options.is_empty(), "empty enum");
                ensure!(
                    wire.is_some() == self.dp.is_some(),
                    "only Tuya enums declare a wire type"
                );
                let mut labels = BTreeSet::new();
                let mut raw = BTreeSet::new();
                for option in options {
                    ensure!(
                        !option.value.is_empty()
                            && wire.is_none_or(|wire| wire.accepts(option.raw))
                            && raw.insert(option.raw)
                            && (self.zcl.is_some() || labels.insert(&option.value)),
                        "duplicate or invalid enum option"
                    );
                }
            }
            FieldKind::Transform { operations, encode, bitmap, min, max, step, .. } => {
                ensure!(self.writable == encode.is_some(), "writable transforms require explicit encode rules");
                if let Some(encode) = encode {
                    ensure!(min.is_some() && max.is_some() && !bitmap, "writable transforms need explicit limits and a numeric wire");
                    super::transform::validate_encode(encode)?;
                }
                ensure!(!bitmap || self.dp.is_some(), "bitmap flag applies only to Tuya datapoints");
                ensure!(self.zcl.as_ref().is_none_or(|attr| attr.report.is_none()),
                    "reporting configuration requires a reversible attribute transform");
                ensure!(!min.zip(*max).is_some_and(|(low, high)| low > high) &&
                    step.is_none_or(|step| step > 0.0), "invalid transform display limits");
                super::transform::validate(operations)?;
            }
            FieldKind::Illuminance => {
                ensure!(!self.writable && self.zcl.as_ref().is_some_and(|zcl|
                    zcl.cluster == 0x0400 && zcl.attribute == 0 && zcl.data_type == types::UINT16),
                    "unsupported illuminance mapping");
            }
            FieldKind::Bitmap | FieldKind::Text => {
                ensure!(!self.writable, "this data type is read-only")
            }
            FieldKind::BatteryHalfPercent => {
                ensure!(
                    !self.writable
                        && self
                            .zcl
                            .as_ref()
                            .is_some_and(|zcl| zcl.data_type == types::UINT8),
                    "battery percentage requires a read-only UINT8 ZCL attribute"
                );
            }
            FieldKind::Bit { bit } => {
                ensure!(
                    !self.writable
                        && self.zcl.as_ref().is_some_and(|zcl| {
                            match zcl.data_type {
                                types::BITMAP8 => *bit < 8,
                                types::BITMAP16 => *bit < 16,
                                _ => false,
                            }
                        }),
                    "invalid read-only ZCL bitmap bit"
                );
            }
            FieldKind::BitMask { mask } => ensure!(
                !self.writable && *mask != 0 && self.zcl.as_ref().is_some_and(|zcl| zcl.data_type == types::BITMAP32),
                "bitmap mask requires a nonzero mask and a read-only BITMAP32 attribute"
            ),
            FieldKind::WeeklySchedule {
                min,
                max,
                step,
                max_transitions,
            } => {
                ensure!(
                    self.writable && min <= max && *step > 0.0 && *max_transitions > 0,
                    "invalid weekly schedule"
                );
            }
            FieldKind::Schedule {
                min,
                max,
                step,
                divisor,
            } => {
                ensure!(
                    min <= max && *step > 0.0 && *divisor > 0.0,
                    "invalid schedule limits"
                );
            }
        }
        Ok(())
    }

    fn compile(self) -> Feature {
        let source = |dp_type, conv| match &self.zcl {
            Some(zcl) => Source::Attr {
                cluster: zcl.cluster,
                attr: zcl.attribute,
                ty: zcl.data_type,
                conv,
                write: if zcl.on_off_command { Write::OnOff } else if self.writable {
                    Write::Attribute
                } else if zcl.report_only {
                    Write::ReportOnly
                } else {
                    Write::No
                },
                report: zcl.report,
                manufacturer: zcl.manufacturer,
            },
            None => Source::Tuya {
                dp: self.dp.expect("validated Tuya datapoint"),
                dp_type,
                conv,
            },
        };
        // Older generated catalogs expressed BatteryPercentageRemaining as a
        // numeric divisor. Keep those profiles on the standard ZCL decoder too.
        let standard_battery = self.key == "battery"
            && !self.writable
            && self.zcl.as_ref().is_some_and(|zcl| {
                zcl.cluster == cluster::POWER_CONFIG
                    && zcl.attribute == 0x0021
                    && zcl.data_type == types::UINT8
                    && zcl.manufacturer.is_none()
            });
        let (kind, source) = match &self.kind {
            FieldKind::Number {
                unit,
                divisor,
                invalid,
                min,
                max,
                step,
                range_keys,
            } => (
                Kind::Numeric {
                    unit: Shared::owned(unit.clone()),
                    min: *min,
                    max: *max,
                    step: *step,
                    range_keys: range_keys
                        .as_ref()
                        .map(|[min, max]| (Shared::owned(min.clone()), Shared::owned(max.clone()))),
                },
                source(
                    dp_type::VALUE,
                    if standard_battery && *divisor == 2.0 && invalid.is_none_or(|raw| raw == 0xff) {
                        Conv::BatteryZclPercentage
                    } else {
                        Conv::Number { divisor: *divisor, invalid: *invalid }
                    },
                ),
            ),
            FieldKind::Binary { wire, on, off, strict } => {
                let (on, off) = (i64::from(*on), i64::from(*off));
                let conv = if *strict { Conv::StrictBool { on, off } } else { Conv::Bool { on, off } };
                (Kind::Binary, source(wire.map_or(dp_type::BOOL, DiscreteWire::ty), conv))
            }
            FieldKind::Enum { wire, options } => {
                let mut seen = BTreeSet::new();
                let raw: Arc<[(i64, Shared<str>)]> = options.iter()
                    .map(|o| (i64::from(o.raw), Shared::owned(o.value.clone()))).collect();
                let labels = options.iter().zip(raw.iter()).filter(|(option, _)| seen.insert(option.value.as_str()))
                    .map(|(_, (_, label))| label.clone()).collect();
                (Kind::Enum { values: EnumLabels::Owned(labels) },
                    source(wire.map_or(dp_type::VALUE, DiscreteWire::ty), Conv::CatalogEnum(raw)))
            }
            FieldKind::Transform { unit, operations, encode, bitmap, min, max, step } => (
                Kind::Numeric { unit: Shared::owned(unit.clone()), min: *min, max: *max, step: *step, range_keys: None },
                source(if *bitmap { dp_type::BITMAP } else { dp_type::VALUE },
                    Conv::Transform { decode: operations.clone().into(), encode: encode.clone().map(Into::into) }),
            ),
            FieldKind::Illuminance => (
                super::common::numeric("lx", None, None, None),
                source(dp_type::VALUE, Conv::Illuminance),
            ),
            FieldKind::Bitmap => (
                super::common::numeric("", None, None, None),
                source(
                    dp_type::BITMAP,
                    Conv::Number {
                        divisor: 1.0,
                        invalid: None,
                    },
                ),
            ),
            FieldKind::Text => (Kind::Text, source(dp_type::STRING, Conv::Text)),
            FieldKind::BatteryHalfPercent => (
                super::common::numeric("%", None, None, None),
                source(dp_type::VALUE, if standard_battery {
                    Conv::BatteryZclPercentage
                } else {
                    Conv::BatteryHalfPercent
                }),
            ),
            FieldKind::Bit { bit } => (
                Kind::Binary,
                source(dp_type::BITMAP, Conv::Bit(u32::from(*bit))),
            ),
            FieldKind::BitMask { mask } => (Kind::Binary, source(dp_type::BITMAP, Conv::BitMask(*mask))),
            FieldKind::WeeklySchedule {
                min,
                max,
                step,
                max_transitions,
            } => (
                Kind::WeeklySchedule {
                    min: *min,
                    max: *max,
                    step: *step,
                    max_transitions: *max_transitions,
                },
                Source::ThermostatSchedule,
            ),
            FieldKind::Schedule {
                min,
                max,
                step,
                divisor,
            } => (
                Kind::Schedule {
                    min: *min,
                    max: *max,
                    step: *step,
                },
                Source::TuyaSchedule {
                    dp: self.dp.expect("validated schedule datapoint"),
                    divisor: *divisor,
                },
            ),
        };
        let access = if self.writable { source.access() } else { super::Access::Read };
        let presets = if self.presets.is_empty() { Presets::Native(&[]) }
            else { Presets::Catalog(Shared::Owned(self.presets.into())) };
        Feature { key: Shared::owned(self.key), label: Shared::owned(self.label),
            description: Shared::owned(self.description), kind, source, place: self.place,
            access, endpoint: self.zcl.as_ref().and_then(|zcl| zcl.endpoint), presets }
    }
}

fn fingerprint(model: Option<&str>, manufacturer: Option<&str>) -> u64 {
    let mut hash = Sha256::new();
    for field in [model, manufacturer] {
        hash.update([u8::from(field.is_some())]);
        if let Some(field) = field {
            hash.update((field.len() as u64).to_le_bytes());
            hash.update(field.as_bytes());
        }
    }
    u64::from_le_bytes(hash.finalize()[..8].try_into().unwrap())
}

struct JsonScan<R> {
    reader: R,
    offset: u64,
}

impl<R: BufRead> JsonScan<R> {
    fn peek(&mut self) -> Result<Option<u8>> {
        Ok(self.reader.fill_buf()?.first().copied())
    }

    fn byte(&mut self) -> Result<u8> {
        let byte = self.peek()?.context("unexpected end of catalog")?;
        self.reader.consume(1);
        self.offset += 1;
        Ok(byte)
    }

    fn skip_space(&mut self) -> Result<()> {
        while matches!(self.peek()?, Some(b' ' | b'\t' | b'\r' | b'\n')) {
            self.byte()?;
        }
        Ok(())
    }

    fn expect(&mut self, expected: u8) -> Result<()> {
        self.skip_space()?;
        ensure!(self.byte()? == expected, "invalid catalog JSON at byte {}", self.offset);
        Ok(())
    }

    fn string(&mut self) -> Result<String> {
        self.expect(b'"')?;
        let mut raw = vec![b'"'];
        loop {
            ensure!(raw.len() < 256, "catalog key is too long");
            let byte = self.byte()?;
            raw.push(byte);
            match byte {
                b'\\' => raw.push(self.byte()?),
                b'"' => return Ok(serde_json::from_slice(&raw)?),
                _ => {}
            }
        }
    }

    fn object(&mut self, raw: &mut Vec<u8>) -> Result<u64> {
        self.expect(b'{')?;
        let offset = self.offset - 1;
        raw.clear();
        raw.push(b'{');
        let mut depth = 1;
        let mut quoted = false;
        while depth != 0 {
            ensure!(raw.len() < MAX_PROFILE_BYTES, "device profile is too large");
            let byte = self.byte()?;
            raw.push(byte);
            if quoted {
                match byte {
                    b'\\' => raw.push(self.byte()?),
                    b'"' => quoted = false,
                    _ => {}
                }
            } else {
                match byte {
                    b'"' => quoted = true,
                    b'{' => depth += 1,
                    b'}' => depth -= 1,
                    _ => {}
                }
            }
        }
        Ok(offset)
    }

    fn next(&mut self, end: u8) -> Result<bool> {
        self.skip_space()?;
        match self.byte()? {
            b',' => Ok(true),
            byte if byte == end => Ok(false),
            _ => anyhow::bail!("invalid catalog separator at byte {}", self.offset),
        }
    }
}

fn scan_index(reader: impl BufRead, allow_missing_model: bool,
    mut inspect: impl FnMut(&str, Option<&str>, &[u8]) -> Result<()>,
) -> Result<Box<[Record]>> {
    let mut scan = JsonScan { reader, offset: 0 };
    let mut records = Vec::new();
    let mut fields = BTreeSet::new();
    let mut keys = BTreeSet::new();
    let mut raw = Vec::new();
    scan.expect(b'{')?;
    loop {
        let key = scan.string()?;
        ensure!(fields.insert(key.clone()), "duplicate catalog field {key}");
        scan.expect(b':')?;
        match key.as_str() {
            "version" => scan.expect(b'1').context("unsupported catalog version")?,
            "profiles" => {
                scan.expect(b'[')?;
                scan.skip_space()?;
                if scan.peek()? == Some(b']') {
                    scan.byte()?;
                } else {
                    loop {
                        let offset = scan.object(&mut raw)?;
                        let profile: Profile = serde_json::from_slice(&raw)
                            .with_context(|| format!("invalid profile at byte {offset}"))?;
                        profile.validate()?;
                        inspect(&profile.model, profile.manufacturer.as_deref(), &raw)?;
                        let key = (profile.model, profile.manufacturer);
                        let manufacturer = key.1.as_deref();
                        let record = |model| Record { hash: fingerprint(model, manufacturer), offset, size: raw.len() as u32 };
                        records.push(record(Some(key.0.as_str())));
                        if allow_missing_model && manufacturer.is_some() {
                            records.push(record(None));
                        }
                        ensure!(keys.insert(key), "duplicate device profile at byte {offset}");
                        if !scan.next(b']')? { break; }
                    }
                }
            }
            _ => anyhow::bail!("unknown catalog field {key}"),
        }
        if !scan.next(b'}')? { break; }
    }
    scan.skip_space()?;
    ensure!(fields.len() == 2 && scan.peek()?.is_none(), "incomplete catalog or trailing JSON");
    records.sort_unstable();
    Ok(records.into_boxed_slice())
}

impl Catalog {
    fn embedded(bytes: &'static [u8], allow_missing_model: bool) -> Result<Self> {
        let index = scan_index(Cursor::new(bytes), allow_missing_model, |_, _, _| Ok(()))?;
        Ok(Self { source: CatalogSource::Embedded(bytes), index: Index::Legacy(index), cache: Mutex::default(), missing: Mutex::default() })
    }

    fn disk(path: &Path, inspect: impl FnMut(&str, Option<&str>, &[u8]) -> Result<()>) -> Result<Self> {
        let file = File::open(path)?;
        ensure!(file.metadata()?.len() <= MAX_CATALOG_BYTES, "legacy catalog exceeds its 1 MiB limit");
        let index = scan_index(BufReader::new(&file), false, inspect)?;
        Ok(Self { source: CatalogSource::Disk(Mutex::new(file)), index: Index::Legacy(index), cache: Mutex::default(), missing: Mutex::default() })
    }

    fn packed(path: &Path, validate: bool) -> Result<Self> {
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        ensure!((16..=MAX_PACKED_BYTES).contains(&length), "invalid packed catalog size");
        let mut header = [0; 16];
        file.read_exact_at(&mut header, 0)?;
        ensure!(&header[..8] == MAGIC, "unknown packed catalog format");
        let count = u32::from_le_bytes(header[8..12].try_into().unwrap()) as usize;
        let metadata_len = u32::from_le_bytes(header[12..].try_into().unwrap()) as usize;
        ensure!((1..=4096).contains(&metadata_len), "invalid catalog metadata size");
        let start = 16 + metadata_len as u64;
        let data_start = start + count as u64 * RECORD_SIZE;
        ensure!(data_start <= length, "truncated catalog index");
        let mut json = vec![0; metadata_len];
        file.read_exact_at(&mut json, 16)?;
        let metadata: Metadata = serde_json::from_slice(&json)?;
        if let Some(compatibility) = &metadata.compatibility {
            compatibility.check()?;
            ensure!(metadata.compiler_revision.as_ref().is_some_and(|revision|
                revision.len() == 12 && revision.bytes().all(|byte| byte.is_ascii_hexdigit())),
                "invalid compiler revision");
        } else {
            ensure!(metadata.compiler_revision.is_none(), "compiler revision requires catalog compatibility metadata");
        }

        ensure!(!metadata.version.is_empty() && metadata.source_commit.len() == 40
            && metadata.source_commit.bytes().all(|b| b.is_ascii_hexdigit())
            && !metadata.license.is_empty(), "incomplete catalog metadata");
        let catalog = Self { source: CatalogSource::Disk(Mutex::new(file)),
            index: Index::Packed { start, count, metadata }, cache: Mutex::default(), missing: Mutex::default() };
        if validate {
            let mut offset = data_start;
            let mut previous = None;
            for index in 0..count {
                let record = catalog.record(index)?;
                ensure!(previous.is_none_or(|previous| record.hash > previous),
                    "duplicate fingerprint or unsorted packed index");
                ensure!(record.offset == offset, "invalid packed profile offset");
                offset += u64::from(record.size);
                ensure!(offset <= length, "packed profile exceeds end of file");
                let (profile, _) = catalog.load_profile(record)?;
                profile.validate()?;
                ensure!(fingerprint(Some(&profile.model), profile.manufacturer.as_deref()) == record.hash,
                    "packed fingerprint does not match its profile");
                profile.check_values()?;
                previous = Some(record.hash);
            }
            ensure!(offset == length, "trailing packed catalog data");
        }
        Ok(catalog)
    }

    fn record(&self, i: usize) -> Result<Record> {
        match &self.index {
            Index::Legacy(index) => Ok(index[i]),
            Index::Packed { start, .. } => {
                let CatalogSource::Disk(file) = &self.source else { unreachable!() };
                let mut raw = [0; RECORD_SIZE as usize];
                file.lock().unwrap().read_exact_at(&mut raw, start + i as u64 * RECORD_SIZE)?;
                Ok(Record {
                    hash: u64::from_le_bytes(raw[..8].try_into().unwrap()),
                    offset: u64::from_le_bytes(raw[8..16].try_into().unwrap()),
                    size: u32::from_le_bytes(raw[16..].try_into().unwrap()),
                })
            }
        }
    }

    fn load_profile(&self, record: Record) -> Result<(Profile, [u8; 32])> {
        ensure!((1..=MAX_PROFILE_BYTES).contains(&(record.size as usize)), "invalid profile size");
        match &self.source {
            CatalogSource::Embedded(bytes) => {
                let start = record.offset as usize;
                let body = &bytes[start..start + record.size as usize];
                Ok((serde_json::from_slice(body)?, Sha256::digest(body).into()))
            }
            CatalogSource::Disk(file) => {
                let mut file = file.lock().unwrap();
                file.seek(SeekFrom::Start(record.offset))?;
                let mut bytes = vec![0; record.size as usize];
                file.read_exact(&mut bytes)?;
                Ok((serde_json::from_slice(&bytes)?, Sha256::digest(&bytes).into()))
            }
        }
    }

    fn lookup(&self, model: Option<&str>, manufacturer: Option<&str>) -> Result<Option<Arc<LoadedProfile>>> {
        let mut cache = self.cache.lock().unwrap();
        if let Some(pos) = cache.iter().position(|(_, profile)| profile.matches(model, manufacturer)) {
            let entry = cache.remove(pos).unwrap();
            let profile = entry.1.clone();
            cache.push_front(entry);
            return Ok(Some(profile));
        }
        let mut missing = self.missing.lock().unwrap();
        if let Some(pos) = missing.iter().position(|(m, vendor)|
            (m.as_deref(), vendor.as_deref()) == (model, manufacturer))
        {
            let entry = missing.remove(pos).unwrap();
            missing.push_front(entry);
            return Ok(None);
        }
        let hash = fingerprint(model, manufacturer);
        let (mut lo, mut hi) = (0, self.index.len());
        while lo < hi {
            let middle = lo + (hi - lo) / 2;
            if self.record(middle)?.hash < hash { lo = middle + 1; } else { hi = middle; }
        }
        for i in lo..self.index.len() {
            let record = self.record(i)?;
            if record.hash != hash { break; }
            let (raw, revision) = self.load_profile(record)?;
            if manufacturer == raw.manufacturer.as_deref() && model.is_none_or(|m| m == raw.model) {
                raw.validate()?;
                let mut profile = raw.compile();
                profile.revision = revision;
                profile.model = model.map(|value| Shared::owned(value.to_owned()));
                profile.manufacturer = manufacturer.map(|value| Shared::owned(value.to_owned()));
                let profile = Arc::new(profile);
                cache.push_front((record.offset, profile.clone()));
                if cache.len() > CACHE_CAPACITY { cache.pop_back(); }
                return Ok(Some(profile));
            }
        }
        if [model, manufacturer].into_iter().flatten().all(|value| value.len() <= 256) {
            missing.push_front((model.map(Box::from), manufacturer.map(Box::from)));
            if missing.len() > NEGATIVE_CAPACITY { missing.pop_back(); }
        }
        Ok(None)
    }

    #[cfg(test)]
    fn find(&self, model: Option<&str>, manufacturer: Option<&str>) -> Option<Arc<LoadedProfile>> {
        self.lookup(model, manufacturer).unwrap()
    }

    fn profile(&self, device: &Device, allow_missing_model: bool) -> Option<Arc<LoadedProfile>> {
        let model = device.model.as_deref();
        let manufacturer = device.manufacturer.as_deref();
        let result: Result<_> = (|| {
            if let Some(model) = model {
                if let Some(vendor) = manufacturer
                    && let Some(exact) = self.lookup(Some(model), Some(vendor))?
                {
                    return Ok(Some(exact));
                }
                return self.lookup(Some(model), None);
            }
            if allow_missing_model && manufacturer.is_some() {
                return self.lookup(None, manufacturer);
            }
            Ok(None)
        })();
        result.unwrap_or_else(|error| {
            tracing::warn!("Cannot look up device profile: {error:#}");
            None
        })
    }
}

impl LoadedProfile {
    fn for_device(&self, device: &Device) -> Shared<Definition> {
        if let Some(legacy) = &self.legacy_valve {
            let version = device.firmware.as_deref().and_then(|s| {
                let mut parts = s.split('.');
                let v: [u32; 3] = [parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next()?.parse().ok()?];
                parts.next().is_none().then_some(v)
            });
            if !version.is_some_and(|v| v >= [1, 4, 0]) {
                return legacy.clone();
            }
        }
        self.definition.clone()
    }

    fn matches(&self, model: Option<&str>, manufacturer: Option<&str>) -> bool {
        self.model.as_deref() == model && self.manufacturer.as_deref() == manufacturer
    }
}

fn resolved_profile(device: &Device) -> Option<(&'static str, Arc<LoadedProfile>)> {
    LOCAL_CATALOG.get().and_then(|catalog| catalog.resolve(device, || GENERATED.read().unwrap().clone()))
        .or_else(|| BUNDLED_CATALOG.get_or_init(|| Catalog::embedded(BUNDLED.as_bytes(), true)
            .expect("bundled device profiles are valid")).profile(device, true).map(|profile| ("bundled", profile)))
        .or_else(|| {
            if super::native_definition(device).is_some() { return None; }
            let catalog = GENERATED.read().unwrap().clone()?;
            catalog.profile(device, false).map(|profile| ("generated", profile))
        })
}

/// Stable across generations when both the profile data and its source are unchanged.
pub(crate) fn revision(device: &Device) -> Option<(&'static str, [u8; 32])> {
    resolved_profile(device).map(|(source, profile)| (source, profile.revision))
}

fn profile(device: &Device) -> Option<Arc<LoadedProfile>> {
    resolved_profile(device).map(|(_, profile)| profile)
}

pub(super) fn definition_with_source(device: &Device) -> Option<(Shared<Definition>, &'static str)> {
    resolved_profile(device).map(|(source, profile)| (profile.for_device(device), source))
}

pub(super) fn definition(device: &Device) -> Option<Shared<Definition>> {
    profile(device).map(|profile| profile.for_device(device))
}

pub(crate) fn inching_channels(device: &Device) -> u8 {
    profile(device).map_or(0, |p| p.inching_channels)
}

pub(crate) fn countdown_state_set(device: &Device) -> bool {
    profile(device).is_some_and(|p| p.countdown_state_set)
}

pub(crate) fn tuya_startup_read(device: &Device) -> bool {
    profile(device).is_some_and(|p| p.tuya_startup_read)
}

pub(crate) fn tuya_switch_channels(device: &Device) -> u8 {
    profile(device).map_or(0, |p| p.tuya_switch_channels)
}

pub(crate) fn query_on_announce(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.query_on_announce)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum LegacyTuya { Sensor, Relay }

pub(crate) fn legacy_tuya(device: &Device) -> Option<LegacyTuya> {
    profile(device).and_then(|p| p.legacy_tuya)
}

pub(crate) fn tuya_state_report_only(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.tuya_state_report_only)
}

pub(crate) fn display_model(device: &Device) -> Option<Shared<str>> {
    profile(device).and_then(|profile| profile.display_model.clone())
}

pub(crate) fn suppress_off_transition(device: &Device) -> bool {
    device.firmware.as_deref().is_some_and(|version| super::ikea::suppress_off_transition(Some(version)))
        && profile(device).is_some_and(|profile| profile.ikea_off_transition)
}

pub(crate) fn ikea_restore_on_announce(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.ikea_restore_on_announce)
}

pub(crate) fn ikea_via_color(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.ikea_via_color)
}

pub(crate) fn supports_ikea_unfreeze(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.ikea_unfreeze)
}

pub(crate) fn ikea_unfreeze(device: &Device) -> bool {
    supports_ikea_unfreeze(device)
        && device.options.get("unfreeze_support").and_then(serde_json::Value::as_bool) != Some(false)
}

pub(crate) fn allows_ota(device: &Device) -> bool {
    profile(device).and_then(|profile|profile.ota).unwrap_or(true)
}

pub(crate) fn skip_default_response(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.skip_default_response)
}

pub(crate) fn tuya_endpoint(device: &Device) -> Option<u8> {
    profile(device).and_then(|profile| profile.tuya_endpoint)
}

pub(crate) fn mqtt_on_off(device: &Device, key: &str) -> bool {
    profile(device).is_some_and(|profile| profile.mqtt_on_off.iter().any(|field| field == &key))
}

pub fn load_local(data_dir: &Path) -> Result<Option<usize>> {
    match Catalog::packed(&data_dir.join(PACKED_FILE), false) {
        Ok(catalog) => *GENERATED.write().unwrap() = Some(Arc::new(catalog)),
        Err(error) if error.downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => {}
        Err(error) => tracing::warn!("Cannot open generated catalog: {error:#}"),
    }
    let path = data_dir.join(FILE_NAME);
    let catalog = match LocalCatalog::open(&path) {
        Ok(catalog) => catalog,
        Err(error) if error.downcast_ref::<std::io::Error>()
            .is_some_and(|error| error.kind() == std::io::ErrorKind::NotFound) => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot load {}", path.display())),
    };
    let count = catalog.catalog.index.len();
    LOCAL_CATALOG.set(catalog).map_err(|_| anyhow::anyhow!("local device catalog is already loaded"))?;
    Ok(Some(count))
}

pub fn validate_packed(path: &Path) -> Result<usize> {
    Ok(Catalog::packed(path, true)?.index.len())
}

impl Profile {
    fn check_values(self) -> Result<()> {
        let model = self.model.clone();
        let device = Device::new("00:00:00:00:00:00:00:00".into(), 0);
        for feature in self.compile().definition.features.iter() {
            if let Source::Command(command) = feature.source
                && let Kind::Enum { values } = &feature.kind
            {
                for value in values.iter() {
                    ensure!(!command.frames(&serde_json::json!(value))?.is_empty(), "empty native command");
                }
                continue;
            }
            if feature.access != super::Access::ReadWrite { continue; }
            let samples = match &feature.kind {
                Kind::Binary => vec![serde_json::json!(false), serde_json::json!(true)],
                Kind::Numeric { .. } => {
                    let (min, max) = feature.range(&device);
                    vec![serde_json::json!(min.or(max).unwrap_or(0.0)),
                        serde_json::json!(max.or(min).unwrap_or(0.0))]
                }
                Kind::Enum { values } => values.iter().map(|v| serde_json::json!(v)).collect(),
                _ => continue,
            };
            for sample in samples {
                let value = feature.validate(&device, sample)
                    .with_context(|| format!("{model}/{} invalid sample", feature.key))?;
                let raw = feature.encode(&value)?;
                match feature.source {
                    Source::Attr { write: Write::Level | Write::ColorTemp, .. } => {
                        ensure!((1..=u16::MAX as i64).contains(&raw), "invalid light command value");
                    }
                    Source::Attr { write: Write::OnOff, .. } => {
                        ensure!((0..=1).contains(&raw), "invalid ZCL On/Off command");
                    }
                    Source::Attr { attr, ty, .. } => {
                        let bytes = crate::zcl::encode_int(ty, raw)
                            .with_context(|| format!("{model}/{} does not fit its ZCL type", feature.key))?;
                        ensure!(!crate::zcl::write_attribute_payload(attr, ty, &bytes).is_empty());
                    }
                    Source::Tuya { dp, dp_type, .. } => {
                        let dp = match dp_type {
                            dp_type::VALUE => crate::tuya::Datapoint::value(dp, raw.try_into()?),
                            dp_type::BOOL => {
                                ensure!((0..=1).contains(&raw), "invalid Tuya BOOL");
                                crate::tuya::Datapoint::bool(dp, raw != 0)
                            }
                            dp_type::ENUM => crate::tuya::Datapoint::enumeration(dp, raw.try_into()?),
                            _ => anyhow::bail!("unsupported writable Tuya wire type"),
                        };
                        let decoded = crate::tuya::parse_datapoints(&crate::tuya::data_request(1, &[dp]));
                        ensure!(decoded.first().and_then(|dp| dp.as_int()) == Some(raw));
                    }
                    _ => continue,
                }
                ensure!(feature.decode_int(raw).is_some(), "{model}/{} write has no matching read value", feature.key);
            }
        }
        Ok(())
    }
}

pub fn benchmark(path: &Path) -> Result<serde_json::Value> {
    use std::time::Instant;
    let start = Instant::now();
    let catalog = Catalog::packed(path, false)?;
    let open_us = start.elapsed().as_micros();
    let count = catalog.index.len();
    ensure!(count > 0, "empty benchmark catalog");
    let samples = count.min(1_000);
    let mut cold_ns = 0;
    for sample in 0..samples {
        let model = format!("BENCH-{:05}", sample * count / samples);
        let start = Instant::now();
        let profile = catalog.lookup(Some(&model), Some("Benchmark"))?.context("missing benchmark profile")?;
        cold_ns += start.elapsed().as_nanos();
        std::hint::black_box(profile);
    }
    catalog.lookup(Some("BENCH-00000"), Some("Benchmark"))?.context("missing benchmark profile")?;
    let start = Instant::now();
    for _ in 0..100_000 {
        std::hint::black_box(catalog.lookup(Some("BENCH-00000"), Some("Benchmark"))?);
    }
    let warm_mean_ns = start.elapsed().as_nanos() as f64 / 100_000.0;
    let start = Instant::now();
    for i in 0..1_000 {
        let model = format!("MISSING-{i}");
        ensure!(catalog.lookup(Some(&model), Some("Benchmark"))?.is_none());
    }
    let negative_miss_us = start.elapsed().as_nanos() as f64 / 1_000_000.0;
    ensure!(catalog.lookup(Some("MISSING-0"), Some("Benchmark"))?.is_none());
    let start = Instant::now();
    for _ in 0..100_000 {
        std::hint::black_box(catalog.lookup(Some("MISSING-0"), Some("Benchmark"))?);
    }
    let negative_hit_ns = start.elapsed().as_nanos() as f64 / 100_000.0;
    Ok(serde_json::json!({"profiles": count, "open_us": open_us,
        "cold_samples": samples, "cold_mean_us": cold_ns as f64 / samples as f64 / 1000.0,
        "warm_mean_ns": warm_mean_ns, "negative_miss_us": negative_miss_us, "negative_hit_ns": negative_hit_ns,
        "cached": catalog.cache.lock().unwrap().len()}))
}

pub fn status(directory: &Path) -> serde_json::Value {
    let generated = GENERATED.read().unwrap().clone();
    let metadata = generated.as_ref().and_then(|catalog| match &catalog.index {
        Index::Packed { metadata, .. } => Some(metadata),
        _ => None,
    });
    let loaded = [LOCAL_CATALOG.get().map(|local| &local.catalog), BUNDLED_CATALOG.get(), generated.as_deref()]
        .into_iter().flatten().map(|catalog| catalog.cache.lock().unwrap().len()).sum::<usize>();
    serde_json::json!({
        "metadata": metadata,
        "generated_profiles": generated.as_ref().map_or(0, |catalog| catalog.index.len()),
        "local_profiles": LOCAL_CATALOG.get().map_or(0, LocalCatalog::overrides),
        "loaded_profiles": loaded,
        "can_rollback": directory.join(PREVIOUS_FILE).is_file(),
    })
}

fn sync_directory(directory: &Path) {
    if let Err(error) = File::open(directory).and_then(|file| file.sync_all()) {
        tracing::warn!("Cannot sync catalog directory: {error}");
    }
}

fn install_file(directory: &Path, staged: &Path, version: Option<&str>) -> Result<Arc<Catalog>> {
    let candidate = Arc::new(Catalog::packed(staged, true)?);
    if let Some(version) = version {
        ensure!(matches!(&candidate.index, Index::Packed { metadata, .. } if metadata.version == version),
            "Downloaded catalog version does not match the GitHub release");
    }
    let active = directory.join(PACKED_FILE);
    let previous = directory.join(PREVIOUS_FILE);
    let backup = staged.with_extension("backup");
    match std::fs::hard_link(&active, &backup) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            File::create(&backup)?.sync_all()?;
        }
        Err(_) => {
            std::fs::copy(&active, &backup)?;
            File::open(&backup)?.sync_all()?;
        }
    }
    std::fs::rename(&backup, previous)?;
    std::fs::rename(staged, active)?;
    sync_directory(directory);
    Ok(candidate)
}

pub(crate) fn active_version() -> Option<String> {
    let active = GENERATED.read().unwrap();
    let Index::Packed { metadata, .. } = &active.as_ref()?.index else { return None; };
    Some(metadata.version.clone())
}

pub fn activate(directory: &Path, staged: &Path, version: Option<&str>) -> Result<usize> {
    let candidate = install_file(directory, staged, version)?;
    let count = candidate.index.len();
    *GENERATED.write().unwrap() = Some(candidate);
    Ok(count)
}

fn restore_file(directory: &Path) -> Result<Option<Arc<Catalog>>> {
    let active = directory.join(PACKED_FILE);
    let previous = directory.join(PREVIOUS_FILE);
    let restore = if previous.metadata()?.len() == 0 {
        std::fs::remove_file(active)?;
        if let Err(error) = std::fs::remove_file(previous) {
            tracing::warn!("Cannot remove catalog rollback marker: {error}");
        }
        None
    } else {
        let previous_catalog = Arc::new(Catalog::packed(&previous, true)?);
        std::fs::rename(previous, active)?;
        Some(previous_catalog)
    };
    sync_directory(directory);
    Ok(restore)
}

pub fn rollback(directory: &Path) -> Result<()> {
    let restore = restore_file(directory)?;
    *GENERATED.write().unwrap() = restore;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn sensor_fixture() -> serde_json::Value {
        let catalog = GENERATED.read().unwrap().clone().unwrap();
        let key = fingerprint(Some("SNZB-02P"), None);
        let record = (0..catalog.index.len()).map(|i| catalog.record(i).unwrap())
            .find(|record| record.hash == key).unwrap();
        let CatalogSource::Disk(file) = &catalog.source else { panic!("expected packed test fixture") };
        let mut bytes = vec![0; record.size as usize];
        file.lock().unwrap().read_exact_at(&mut bytes, record.offset).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }
    use serde_json::json;

    #[test]
    fn scene_inching_follows_relay_count_without_enabling_switch_setup() {
        let mut data = json!({
            "model":"TS0726","manufacturer":"_test","vendor":"Tuya","card":"outlet",
            "description":"Scene switch","features":[],"tuya_inching_reports":true,
            "extends":[
                {"type":"relay_bank","endpoints":{"l1":1,"l2":2},"tuya_countdown":true},
                {"type":"remote_on_off","commands":["tuya_scene"],"bind":true,"endpoints":{"1":1,"2":2,"3":3}}
            ]
        });
        let decode = |value: &serde_json::Value| serde_json::from_value::<Profile>(value.clone()).unwrap();
        let profile = decode(&data);
        profile.validate().unwrap();
        let loaded = profile.compile();
        assert_eq!(loaded.inching_channels, 2);
        assert_eq!(loaded.tuya_switch_channels, 0);
        data["extends"][0]["endpoints"] = json!({"l1":1,"l2":3});
        assert!(decode(&data).validate().is_err());
        data["extends"][0] = json!({"type":"on_off","tuya_countdown":true});
        assert_eq!(decode(&data).inching_channels(), 1);
        data["extends"][0]["tuya_countdown"] = json!(false);
        assert!(decode(&data).validate().is_err());
        data["tuya_inching_reports"] = json!(false);
        assert_eq!(decode(&data).inching_channels(), 0);
    }

    #[test]
    fn numeric_presets_are_wire_values_and_preserve_validation() {
        let mut profile = json!({
            "model":"test", "manufacturer":"_test", "description":"test", "card":"sensor",
            "features":[{"key":"interval","label":"Interval","place":"config","dp":1,"writable":true,
                "kind":{"type":"number","unit":"s","min":5,"max":60,"step":5,"divisor":2},
                "presets":[{"name":"default","value":30,"description":"Default value"}]}]
        });
        let decoded: Profile = serde_json::from_value(profile.clone()).unwrap();
        decoded.validate().unwrap();
        let compiled = decoded.compile();
        let feature = &compiled.definition.features[0];
        let device = Device::new("00:00:00:00:00:00:00:00".into(), 1);
        assert_eq!(json!(feature)["presets"][0]["value"], json!(30.0));
        assert_eq!(feature.encode(&feature.validate(&device, json!(30)).unwrap()).unwrap(), 60);
        assert!(feature.validate(&device, json!("default")).is_err());
        profile["features"][0]["presets"][0]["value"] = json!(31);
        assert!(serde_json::from_value::<Profile>(profile).unwrap().validate().is_err());
    }

    #[test]
    fn strict_tuya_binary_lookup_safely_ignores_unspecified_codes() {
        let field: Field = serde_json::from_value(json!({
            "key":"quiet","label":"Quiet","place":"config","dp":1,"writable":true,"mqtt_on_off":true,
            "kind":{"type":"binary","wire":"enum","on":2,"off":1,"strict":true}
        })).unwrap();
        field.validate().unwrap();
        let feature = field.compile();
        assert_eq!(feature.decode_int(2), Some(json!(true)));
        assert_eq!(feature.decode_int(1), Some(json!(false)));
        assert_eq!(feature.decode_int(0), None);
        assert_eq!(feature.encode(&json!(true)).unwrap(), 2);
        assert_eq!(feature.encode(&json!(false)).unwrap(), 1);
    }

    #[test]
    fn native_light_and_manual_features_compose_without_conflicts() {
        let mut input = json!({
            "model": "test", "vendor": "test", "description": "test", "card": "light",
            "extends": [
                {"type": "light", "brightness": true, "effect": true,
                    "color_temp": {"min": 153, "max": 500, "startup": true}},
                {"type": "identify"}
            ],
            "features": [{"key":"humidity","label":"Humidity","place":"card",
                "kind":{"type":"number","unit":"%","divisor":100},
                "zcl":{"cluster":1029,"attribute":0,"data_type":33}}]
        });
        let profile: Profile = serde_json::from_value(input.clone()).unwrap();
        profile.validate().unwrap();
        let compiled = profile.compile();
        let effect = compiled.definition.features.iter().find(|feature| feature.key == "effect").unwrap();
        let Source::Command(command) = effect.source else { panic!("expected a ZCL command"); };
        assert_eq!(command.frames(&json!("finish_effect")).unwrap()[0], super::super::common::trigger_effect_frame(254));
        assert!(command.frames(&json!("invalid")).is_err());
        input["extends"][1] = json!({"type":"humidity"});
        assert!(serde_json::from_value::<Profile>(input.clone()).unwrap().validate().is_err());
        input["extends"][0]["color_temp"]["min"] = json!(600);
        assert!(serde_json::from_value::<Profile>(input).unwrap().validate().is_err());
    }

    #[test]
    fn existing_numeric_battery_profiles_enforce_zcl_percentage_range() {
        let input = json!({
            "key": "battery",
            "label": "Battery",
            "place": "diagnostic",
            "kind": {"type":"number","unit":"%","divisor":2,"invalid":255,"min":0,"max":100},
            "zcl": {"cluster":1,"attribute":33,"data_type":32}
        });
        let field: Field = serde_json::from_value(input.clone()).unwrap();
        field.validate().unwrap();
        let Source::Attr { conv, .. } = field.compile().source else {
            panic!("expected a ZCL attribute");
        };
        assert_eq!(conv.decode_int(69), Some(json!(34.5)));
        assert_eq!(conv.decode_int(200), Some(json!(100)));
        assert_eq!(conv.decode_int(201), None);

        let mut private = input;
        private["zcl"]["manufacturer"] = json!(0x1234);
        let field: Field = serde_json::from_value(private).unwrap();
        let Source::Attr { conv, .. } = field.compile().source else {
            panic!("expected a manufacturer-specific attribute");
        };
        assert!(matches!(conv, Conv::Number { .. }));
    }

    fn packed_fixture(profile: &serde_json::Value, version: &str) -> Vec<u8> {
        let body = serde_json::to_vec(profile).unwrap();
        let metadata = serde_json::to_vec(&json!({
            "version": version, "source_commit": "0".repeat(40), "license": "MIT",
        })).unwrap();
        let mut bytes = MAGIC.to_vec();
        bytes.extend(1u32.to_le_bytes());
        bytes.extend((metadata.len() as u32).to_le_bytes());
        bytes.extend(metadata);
        bytes.extend(fingerprint(profile["model"].as_str(), profile["manufacturer"].as_str()).to_le_bytes());
        bytes.extend((bytes.len() as u64 + 12).to_le_bytes());
        bytes.extend((body.len() as u32).to_le_bytes());
        bytes.extend(body);
        bytes
    }

    #[test]
    fn stock_tuya_profiles_follow_the_packed_catalog_and_custom_overrides_stay_local() {
        let dir = std::env::temp_dir().join(format!("zhub-legacy-tuya-{}",
            u64::from_le_bytes(crate::store::random_bytes::<8>())));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join(FILE_NAME);
        let stock = include_str!("../../tools/z2m-compiler/reference/legacy-tuya.json");
        std::fs::write(&path, stock).unwrap();
        let local = LocalCatalog::open(&path).unwrap();
        assert_eq!(local.stock.len(), 92);
        assert_eq!(local.overrides(), 0);

        let mut device = Device::new("00:00:00:00:00:00:00:00".into(), 0);
        device.model = Some("TS0601".into());
        device.manufacturer = Some("_TZE200_ysm4dsb1".into());
        let mut upgraded: serde_json::Value = serde_json::from_str(stock).unwrap();
        upgraded["profiles"][0]["description"] = json!("Catalog description");
        let package = dir.join(PACKED_FILE);
        std::fs::write(&package, packed_fixture(&upgraded["profiles"][0], "current")).unwrap();
        let generated = Arc::new(Catalog::packed(&package, true).unwrap());
        let (source, profile) = local.resolve(&device, || Some(generated.clone())).unwrap();
        assert_eq!(source, "generated");
        assert_eq!(profile.definition.description.as_str(), "Catalog description");
        assert!(local.catalog.cache.lock().unwrap().is_empty());
        let (source, original) = local.resolve(&device, || None).unwrap();
        assert_eq!(source, "legacy_tuya");
        let unrelated = GENERATED.read().unwrap().clone().unwrap();
        let (source, _) = local.resolve(&device, || Some(unrelated)).unwrap();
        assert_eq!(source, "legacy_tuya");

        let mut reformatted: serde_json::Value = serde_json::from_str(stock).unwrap();
        std::fs::write(&path, serde_json::to_vec(&reformatted).unwrap()).unwrap();
        assert_eq!(LocalCatalog::open(&path).unwrap().overrides(), 0);

        reformatted["profiles"][0]["description"] = json!("Custom description");
        std::fs::write(&path, serde_json::to_vec(&reformatted).unwrap()).unwrap();
        let custom = LocalCatalog::open(&path).unwrap();
        assert_eq!(custom.overrides(), 1);
        let (source, profile) = custom.resolve(&device, || Some(generated)).unwrap();
        assert_eq!(source, "local");
        assert_eq!(profile.definition.description.as_str(), "Custom description");
        assert_ne!(profile.revision, original.revision);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn packed_replacement_and_rollback_leave_open_generations_usable() {
        let dir = std::env::temp_dir().join(format!("zhub-packed-{}",
            u64::from_le_bytes(crate::store::random_bytes::<8>())));
        std::fs::create_dir(&dir).unwrap();
        let staged = dir.join("incoming.next");
        let bytes = |description| {
            let mut profile = sensor_fixture();
            profile["description"] = json!(description);
            packed_fixture(&profile, description)
        };
        std::fs::write(&staged, bytes("first")).unwrap();
        assert!(install_file(&dir, &staged, Some("wrong-version")).is_err());
        assert!(!dir.join(PACKED_FILE).exists());
        let first = install_file(&dir, &staged, Some("first")).unwrap();
        std::fs::write(&staged, bytes("second")).unwrap();
        let second = install_file(&dir, &staged, None).unwrap();
        let description = |catalog: &Catalog| catalog.find(Some("SNZB-02P"), None)
            .unwrap().definition.description.to_string();
        assert_eq!(description(&first), "first");
        assert_eq!(description(&second), "second");
        assert_eq!(description(&restore_file(&dir).unwrap().unwrap()), "first");
        assert_eq!(description(&second), "second");
        let active = Catalog::packed(&dir.join(PACKED_FILE), false).unwrap();
        for i in 0..100 {
            assert!(active.find(Some("SNZB-02P"), Some(&i.to_string())).is_none());
        }
        assert_eq!(active.missing.lock().unwrap().len(), NEGATIVE_CAPACITY);
        assert!(active.find(Some("SNZB-02P"), None).is_some());

        // A truncated on-disk index returns an error and leaves the negative LRU untouched.
        let broken = Catalog::packed(&dir.join(PACKED_FILE), false).unwrap();
        std::fs::OpenOptions::new().write(true).open(dir.join(PACKED_FILE)).unwrap().set_len(16).unwrap();
        assert!(broken.lookup(Some("not-cached"), None).is_err());
        assert!(broken.missing.lock().unwrap().is_empty());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn legacy_lookup_loads_one_profile_and_eviction_keeps_outstanding_features_alive() {
        let directory = std::env::temp_dir().join(format!("zhub-catalog-test-{}",
            u64::from_le_bytes(crate::store::random_bytes::<8>())));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join(FILE_NAME);
        let mut original: serde_json::Value = serde_json::from_str(BUNDLED).unwrap();
        let template = original["profiles"][0].clone();
        original["profiles"] = serde_json::Value::Array((0..=CACHE_CAPACITY).map(|n| {
            let mut row = template.clone();
            row["model"] = json!(format!("Model {n}"));
            row["manufacturer"] = json!("test");
            row
        }).collect());
        std::fs::write(&path, serde_json::to_vec(&original).unwrap()).unwrap();
        let catalog = Catalog::disk(&path, |_, _, _| Ok(())).unwrap();
        assert_eq!(catalog.cache.lock().unwrap().len(), 0);
        let first = catalog.find(Some("Model 0"), Some("test")).unwrap();
        assert!(Arc::ptr_eq(&first, &catalog.find(Some("Model 0"), Some("test")).unwrap()));
        let features = first.definition.features.clone();
        drop(first);
        for n in 1..=CACHE_CAPACITY {
            assert!(catalog.find(Some(&format!("Model {n}")), Some("test")).is_some());
        }
        let cache = catalog.cache.lock().unwrap();
        assert_eq!(cache.len(), CACHE_CAPACITY);
        assert!(!cache.iter().any(|(_, profile)| profile.matches(Some("Model 0"), Some("test"))));
        drop(cache);
        assert!(features.iter().any(|feature| feature.key == "setpoint"));
        assert!(catalog.find(Some("Model 0"), Some("other")).is_none());
        std::fs::write(directory.join(PACKED_FILE), b"previous catalog").unwrap();
        let bad = directory.join("invalid.next");
        std::fs::write(&bad, b"corrupt").unwrap();
        assert!(activate(&directory, &bad, None).is_err());
        assert_eq!(std::fs::read(directory.join(PACKED_FILE)).unwrap(), b"previous catalog");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn rejects_an_invalid_catalog_before_registering_its_profiles() {
        let mut examples: serde_json::Value =
            serde_json::from_str(include_str!("../../profiles/examples.json")).unwrap();
        examples["profiles"][0]["features"][0]["kind"]["divisor"] = serde_json::json!(0);
        assert!(scan_index(Cursor::new(serde_json::to_vec(&examples).unwrap()), false, |_, _, _| Ok(())).is_err());
        assert!(scan_index(Cursor::new(br#"{"version":2,"profiles":[]}"#), false, |_, _, _| Ok(())).is_err());

        let mut sonoff = json!({"version":1, "profiles":[sensor_fixture()]});
        sonoff["profiles"][0]["features"][0]["dp"] = json!(1);
        assert!(scan_index(Cursor::new(serde_json::to_vec(&sonoff).unwrap()), false, |_, _, _| Ok(())).is_err());
    }

    #[test]
    fn catalog_snzb_02p_preserves_the_compiled_definition() {
        assert_profile_parity("SNZB-02P", &super::super::sonoff::SNZB_02P);
    }

    #[test]
    fn catalog_snzb_02d_preserves_the_compiled_definition() {
        assert_profile_parity("SNZB-02D", &super::super::sonoff::SNZB_02D);
    }

    #[test]
    fn catalog_trvzb_preserves_the_compiled_definition() {
        assert_profile_parity("TRVZB", &super::super::sonoff::TRVZB);
    }

    fn assert_profile_parity(model: &str, previous: &Definition) {
        let mut device = Device::new("00:00:00:00:00:00:00:01".into(), 1);
        device.model = Some(model.into());
        assert_eq!(super::super::definition_info(&device).unwrap().source, "generated");
        let current = super::super::definition(&device).unwrap();
        assert_eq!(current.vendor, previous.vendor);
        assert_eq!(current.description, previous.description);
        assert_eq!(current.name, previous.name);
        assert_eq!(current.card, previous.card);
        assert_eq!(&*current.binds, &*previous.binds);
        assert_eq!(current.time_base, previous.time_base);
        assert_eq!(current.tuya_time_since_2000, previous.tuya_time_since_2000);
        assert_eq!(json!(current.features), json!(previous.features));
        let source = |feature: &Feature| match feature.source.clone() {
            Source::Attr {
                cluster,
                attr,
                ty,
                manufacturer,
                write,
                report,
                conv,
            } => (cluster, attr, ty, manufacturer, write, report, conv.clone()),
            _ => panic!("{} must be a ZCL attribute", feature.key),
        };
        for (new, old) in current.features.iter().zip(previous.features.iter()) {
            if matches!(old.source, Source::ThermostatSchedule) {
                assert!(matches!(new.source, Source::ThermostatSchedule));
                continue;
            }
            let (c, a, t, m, w, r, new_conv) = source(new);
            let (oc, oa, ot, om, ow, or, old_conv) = source(old);
            assert_eq!((c,a,t,m,w,r), (oc,oa,ot,om,ow,or), "{}", new.key);
            if let (Conv::CatalogEnum(new), Conv::Enum(old)) = (&new_conv, &old_conv) {
                assert_eq!(new.iter().map(|(id, value)| (*id, value.as_str())).collect::<Vec<_>>(), *old);
            } else { assert_eq!(new_conv, old_conv); }
            for raw in [-32768, -115, 0, 1, 2, 157, 199, 200, 254, 255, 2213, 65535] {
                assert_eq!(new.decode_int(raw), old.decode_int(raw), "{}", new.key);
            }
            if new.access == super::super::Access::ReadWrite {
                let payload = |feature: &Feature, value: serde_json::Value| {
                    let (_, attr, ty, ..) = source(feature);
                    let value = feature.validate(&device, value).unwrap();
                    let bytes =
                        crate::zcl::encode_int(ty, feature.encode(&value).unwrap()).unwrap();
                    crate::zcl::write_attribute_payload(attr, ty, &bytes)
                };
                let values = match &old.kind {
                    Kind::Numeric {
                        min: Some(min),
                        max: Some(max),
                        ..
                    } => vec![json!(min), json!((min + max) / 2.0 + 0.35), json!(max)],
                    Kind::Enum { values } => values.iter().map(|value| json!(value)).collect(),
                    Kind::Binary => vec![json!(false), json!(true)],
                    _ => panic!("unexpected writable feature {}", new.key),
                };
                for value in values {
                    assert_eq!(
                        payload(new, value.clone()),
                        payload(old, value),
                        "{}",
                        new.key
                    );
                }
            }
        }
        assert_eq!(
            super::super::default_name(&device).as_deref(),
            Some(previous.name.as_deref().unwrap_or(model))
        );
        device.manufacturer = Some("SONOFF".into());
        assert_eq!(json!(super::super::definition(&device).unwrap().features), json!(current.features));
        device.model = None;
        assert!(definition(&device).is_none());
    }
}
