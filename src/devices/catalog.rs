//! Data-only device profiles. Tuya datapoints and ZCL attributes use the same
//! feature handling as Rust definitions.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::{Card, Conv, Definition, Feature, Kind, Place, Report, Source, TimeBase, Write};
use crate::store::Device;
use crate::tuya::dp_type;
use crate::zcl::types;

const BUNDLED: &str = include_str!("../../profiles/default.json");
const SONOFF: &str = include_str!("../../profiles/sonoff.json");
const FILE_NAME: &str = "device-profiles.json";
const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
static BUNDLED_CATALOG: OnceLock<Catalog> = OnceLock::new();
static SONOFF_CATALOG: OnceLock<Catalog> = OnceLock::new();
static LOCAL_CATALOG: OnceLock<Catalog> = OnceLock::new();

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Catalog {
    version: u8,
    profiles: Vec<Profile>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    model: String,
    manufacturer: Option<String>,
    vendor: Option<String>,
    name: Option<String>,
    description: String,
    card: Card,
    #[serde(default = "yes")]
    tuya_time_since_2000: bool,
    #[serde(default)]
    query_on_announce: bool,
    tuya_endpoint: Option<u8>,
    #[serde(default)]
    binds: Vec<u16>,
    #[serde(default)]
    time_base: TimeBase,
    features: Vec<Field>,
    #[serde(skip)]
    compiled_features: OnceLock<Vec<Feature>>,
    #[serde(skip)]
    definition: OnceLock<Definition>,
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
    kind: FieldKind,
    #[serde(skip)]
    enum_values: OnceLock<EnumValues>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct ZclAttribute {
    cluster: u16,
    attribute: u16,
    data_type: u8,
    report: Option<Report>,
}

#[derive(Debug)]
struct EnumValues {
    labels: Vec<&'static str>,
    raw: Vec<(i64, &'static str)>,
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
    },
    Enum {
        wire: Option<DiscreteWire>,
        options: Vec<EnumOption>,
    },
    Bitmap,
    Text,
    BatteryHalfPercent,
    Bit {
        bit: u8,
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

impl Catalog {
    pub(super) fn parse(text: &[u8]) -> Result<Self> {
        let catalog: Self = serde_json::from_slice(text).context("invalid device profile JSON")?;
        ensure!(
            catalog.version == 1,
            "unsupported device profile version {}",
            catalog.version
        );
        let mut fingerprints = BTreeSet::new();
        for profile in &catalog.profiles {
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
                    && !profile.features.is_empty(),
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
            ensure!(
                fingerprints.insert((&profile.model, &profile.manufacturer)),
                "duplicate device profile for {} / {:?}",
                profile.model,
                profile.manufacturer
            );
            let mut keys = BTreeSet::new();
            let mut datapoints = BTreeSet::new();
            let mut attributes = BTreeSet::new();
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
                        && feature.dp.is_none_or(|dp| datapoints.insert(dp))
                        && feature
                            .zcl
                            .as_ref()
                            .is_none_or(|zcl| attributes.insert((zcl.cluster, zcl.attribute))),
                    "duplicate feature, datapoint or attribute in {}: {}",
                    profile.model,
                    feature.key
                );
                feature
                    .validate()
                    .with_context(|| format!("{}: {}", profile.model, feature.key))?;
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
        }
        Ok(catalog)
    }

    fn profile(
        &'static self,
        device: &Device,
        allow_missing_model: bool,
    ) -> Option<&'static Profile> {
        self.profiles
            .iter()
            .filter(|profile| {
                profile
                    .manufacturer
                    .as_deref()
                    .is_none_or(|manufacturer| device.manufacturer.as_deref() == Some(manufacturer))
                    && match device.model.as_deref() {
                        Some(model) => model == profile.model,
                        None => allow_missing_model && profile.manufacturer.is_some(),
                    }
            })
            .max_by_key(|profile| profile.manufacturer.is_some())
    }
}

impl Profile {
    fn definition(&'static self) -> &'static Definition {
        self.definition.get_or_init(|| Definition {
            fingerprint: &[],
            vendor: self.vendor.as_deref().unwrap_or("Tuya"),
            description: &self.description,
            name: self.name.as_deref(),
            card: self.card,
            features: self
                .compiled_features
                .get_or_init(|| self.features.iter().map(Field::compile).collect()),
            binds: &self.binds,
            time_base: self.time_base,
            tuya_time_since_2000: self.tuya_time_since_2000,
        })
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
            ensure!(
                matches!(
                    self.kind,
                    FieldKind::Number { .. }
                        | FieldKind::BatteryHalfPercent
                        | FieldKind::Enum { .. }
                        | FieldKind::Binary { .. }
                        | FieldKind::Bit { .. }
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
                ),
                "unsupported ZCL field type"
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
            FieldKind::Binary { wire, on, off } => {
                ensure!(
                    wire.is_some() == self.dp.is_some()
                        && on != off
                        && wire.is_none_or(|wire| wire.accepts(*on) && wire.accepts(*off)),
                    "invalid binary values"
                );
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

    fn compile(&'static self) -> Feature {
        let source = |dp_type, conv| match &self.zcl {
            Some(zcl) => Source::Attr {
                cluster: zcl.cluster,
                attr: zcl.attribute,
                ty: zcl.data_type,
                conv,
                write: if self.writable {
                    Write::Attribute
                } else {
                    Write::No
                },
                report: zcl.report,
                manufacturer: None,
            },
            None => Source::Tuya {
                dp: self.dp.expect("validated Tuya datapoint"),
                dp_type,
                conv,
            },
        };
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
                    unit,
                    min: *min,
                    max: *max,
                    step: *step,
                    range_keys: range_keys
                        .as_ref()
                        .map(|[min, max]| (min.as_str(), max.as_str())),
                },
                source(
                    dp_type::VALUE,
                    Conv::Number {
                        divisor: *divisor,
                        invalid: *invalid,
                    },
                ),
            ),
            FieldKind::Binary { wire, on, off } => (
                Kind::Binary,
                source(
                    wire.map_or(dp_type::BOOL, DiscreteWire::ty),
                    Conv::Bool {
                        on: i64::from(*on),
                        off: i64::from(*off),
                    },
                ),
            ),
            FieldKind::Enum { wire, options } => {
                let values = self.enum_values.get_or_init(|| {
                    let mut seen = BTreeSet::new();
                    EnumValues {
                        labels: options
                            .iter()
                            .map(|o| o.value.as_str())
                            .filter(|value| seen.insert(*value))
                            .collect(),
                        raw: options
                            .iter()
                            .map(|o| (i64::from(o.raw), o.value.as_str()))
                            .collect(),
                    }
                });
                (
                    Kind::Enum {
                        values: &values.labels,
                    },
                    source(
                        wire.map_or(dp_type::VALUE, DiscreteWire::ty),
                        Conv::Enum(&values.raw),
                    ),
                )
            }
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
                source(dp_type::VALUE, Conv::BatteryHalfPercent),
            ),
            FieldKind::Bit { bit } => (
                Kind::Binary,
                source(dp_type::BITMAP, Conv::Bit(u32::from(*bit))),
            ),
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
        let feature = Feature::new(&self.key, &self.label, kind, self.place, source)
            .describe(&self.description);
        if self.writable {
            feature
        } else {
            feature.read_only()
        }
    }
}

fn profile(device: &Device) -> Option<&'static Profile> {
    LOCAL_CATALOG
        .get()
        .and_then(|catalog| catalog.profile(device, false))
        .or_else(|| {
            BUNDLED_CATALOG
                .get_or_init(|| {
                    Catalog::parse(BUNDLED.as_bytes()).expect("bundled device profiles are valid")
                })
                .profile(device, true)
        })
        .or_else(|| {
            SONOFF_CATALOG
                .get_or_init(|| {
                    Catalog::parse(SONOFF.as_bytes()).expect("bundled SONOFF profiles are valid")
                })
                .profile(device, false)
        })
}

pub(super) fn definition(device: &Device) -> Option<&'static Definition> {
    profile(device).map(Profile::definition)
}

pub(crate) fn query_on_announce(device: &Device) -> bool {
    profile(device).is_some_and(|profile| profile.query_on_announce)
}

pub(crate) fn tuya_endpoint(device: &Device) -> Option<u8> {
    profile(device).and_then(|profile| profile.tuya_endpoint)
}

pub(crate) fn mqtt_on_off(device: &Device, key: &str) -> bool {
    profile(device).is_some_and(|profile| {
        profile
            .features
            .iter()
            .any(|field| field.mqtt_on_off && field.key == key)
    })
}

/// Read an optional site catalog alongside state.json. Its entries take precedence
/// over bundled profiles. A bad or missing file never prevents the hub from starting.
pub fn load_local(data_dir: &Path) -> Result<Option<usize>> {
    let path = data_dir.join(FILE_NAME);
    let file = match File::open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("cannot open {}", path.display())),
    };
    let mut bytes = Vec::new();
    file.take(MAX_CATALOG_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_CATALOG_BYTES,
        "device catalog exceeds 1 MiB"
    );
    let catalog =
        Catalog::parse(&bytes).with_context(|| format!("cannot load {}", path.display()))?;
    let count = catalog.profiles.len();
    ensure!(
        LOCAL_CATALOG.set(catalog).is_ok(),
        "local device catalog has already been loaded"
    );
    Ok(Some(count))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn rejects_an_invalid_catalog_before_registering_its_profiles() {
        let mut examples: serde_json::Value =
            serde_json::from_str(include_str!("../../profiles/examples.json")).unwrap();
        examples["profiles"][0]["features"][0]["kind"]["divisor"] = serde_json::json!(0);
        assert!(Catalog::parse(&serde_json::to_vec(&examples).unwrap()).is_err());
        assert!(Catalog::parse(br#"{"version":2,"profiles":[]}"#).is_err());

        let mut sonoff: serde_json::Value = serde_json::from_str(SONOFF).unwrap();
        sonoff["profiles"][0]["features"][0]["dp"] = json!(1);
        assert!(Catalog::parse(&serde_json::to_vec(&sonoff).unwrap()).is_err());
    }

    #[test]
    fn bundled_snzb_02p_preserves_the_compiled_definition() {
        assert_profile_parity("SNZB-02P", &super::super::sonoff::SNZB_02P);
    }

    #[test]
    fn bundled_snzb_02d_preserves_the_compiled_definition() {
        assert_profile_parity("SNZB-02D", &super::super::sonoff::SNZB_02D);
    }

    #[test]
    fn bundled_trvzb_preserves_the_compiled_definition() {
        assert_profile_parity("TRVZB", &super::super::sonoff::TRVZB);
    }

    fn assert_profile_parity(model: &str, previous: &Definition) {
        let mut device = Device::new("00:00:00:00:00:00:00:01".into(), 1);
        device.model = Some(model.into());
        let bundled = super::super::definition(&device).unwrap();
        assert_eq!(bundled.vendor, previous.vendor);
        assert_eq!(bundled.description, previous.description);
        assert_eq!(bundled.name, previous.name);
        assert_eq!(bundled.card, previous.card);
        assert_eq!(bundled.binds, previous.binds);
        assert_eq!(bundled.time_base, previous.time_base);
        assert_eq!(bundled.tuya_time_since_2000, previous.tuya_time_since_2000);
        assert_eq!(json!(bundled.features), json!(previous.features));
        let source = |feature: &Feature| match feature.source {
            Source::Attr {
                cluster,
                attr,
                ty,
                manufacturer,
                write,
                report,
                conv,
            } => (cluster, attr, ty, manufacturer, write, report, conv),
            _ => panic!("{} must be a ZCL attribute", feature.key),
        };
        for (new, old) in bundled.features.iter().zip(previous.features) {
            if matches!(old.source, Source::ThermostatSchedule) {
                assert!(matches!(new.source, Source::ThermostatSchedule));
                continue;
            }
            assert_eq!(source(new), source(old), "{}", new.key);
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
                let values = match old.kind {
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
            Some(previous.name.unwrap_or(model))
        );
        device.manufacturer = Some("SONOFF".into());
        assert!(std::ptr::eq(
            super::super::definition(&device).unwrap(),
            bundled
        ));
        device.model = None;
        assert!(definition(&device).is_none());
    }
}
