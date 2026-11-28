//! Data-only Tuya profiles. The catalog is loaded once at startup and shares
//! the same feature validation, Tuya encoding and device views as Rust definitions.

use std::collections::BTreeSet;
use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::OnceLock;

use anyhow::{Context, Result, ensure};
use serde::Deserialize;

use super::{Card, Conv, Definition, Feature, Kind, Place, Source, TimeBase};
use crate::store::Device;
use crate::tuya::dp_type;

const BUNDLED: &str = include_str!("../../profiles/default.json");
const FILE_NAME: &str = "device-profiles.json";
const MAX_CATALOG_BYTES: u64 = 1024 * 1024;
static BUNDLED_CATALOG: OnceLock<Catalog> = OnceLock::new();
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
    manufacturer: String,
    name: String,
    description: String,
    card: Card,
    #[serde(default = "yes")]
    tuya_time_since_2000: bool,
    #[serde(default)]
    query_on_announce: bool,
    tuya_endpoint: Option<u8>,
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
    dp: u8,
    #[serde(default)]
    writable: bool,
    #[serde(default)]
    mqtt_on_off: bool,
    kind: FieldKind,
    #[serde(skip)]
    enum_values: OnceLock<EnumValues>,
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
        min: Option<f64>,
        max: Option<f64>,
        step: Option<f64>,
        range_keys: Option<[String; 2]>,
    },
    Binary {
        wire: DiscreteWire,
        on: u8,
        off: u8,
    },
    Enum {
        wire: DiscreteWire,
        options: Vec<EnumOption>,
    },
    Bitmap,
    Text,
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
                    && !profile.manufacturer.trim().is_empty()
                    && !profile.name.trim().is_empty()
                    && !profile.features.is_empty(),
                "incomplete device profile"
            );
            ensure!(
                profile.tuya_endpoint.is_none_or(|ep| (1..=240).contains(&ep)),
                "invalid Tuya endpoint for {}", profile.name
            );
            ensure!(
                fingerprints.insert((&profile.model, &profile.manufacturer)),
                "duplicate device profile for {} / {}",
                profile.model,
                profile.manufacturer
            );
            let mut keys = BTreeSet::new();
            let mut datapoints = BTreeSet::new();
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
                    keys.insert(feature.key.as_str()) && datapoints.insert(feature.dp),
                    "duplicate feature or datapoint in {}: {}",
                    profile.name,
                    feature.key
                );
                feature
                    .validate()
                    .with_context(|| format!("{}: {}", profile.name, feature.key))?;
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
        let manufacturer = device.manufacturer.as_deref()?;
        self.profiles.iter().find(|p| {
            p.manufacturer == manufacturer
                && match device.model.as_deref() {
                    Some(model) => model == p.model,
                    None => allow_missing_model,
                }
        })
    }
}

impl Profile {
    fn definition(&'static self) -> &'static Definition {
        self.definition.get_or_init(|| Definition {
            fingerprint: &[],
            vendor: "Tuya",
            description: &self.description,
            name: Some(&self.name),
            card: self.card,
            features: self
                .compiled_features
                .get_or_init(|| self.features.iter().map(Field::compile).collect()),
            binds: &[],
            time_base: TimeBase::Zigbee2000,
            tuya_time_since_2000: self.tuya_time_since_2000,
        })
    }
}

impl Field {
    fn validate(&self) -> Result<()> {
        ensure!(!self.label.trim().is_empty(), "missing label");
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
                    on != off && wire.accepts(*on) && wire.accepts(*off),
                    "invalid binary values"
                );
            }
            FieldKind::Enum { wire, options } => {
                ensure!(!options.is_empty(), "empty enum");
                let mut labels = BTreeSet::new();
                let mut raw = BTreeSet::new();
                for option in options {
                    ensure!(
                        !option.value.is_empty()
                            && wire.accepts(option.raw)
                            && raw.insert(option.raw)
                            && labels.insert(&option.value),
                        "duplicate or invalid enum option"
                    );
                }
            }
            FieldKind::Bitmap | FieldKind::Text => {
                ensure!(!self.writable, "this data type is read-only")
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
        let source = |dp_type, conv| Source::Tuya {
            dp: self.dp,
            dp_type,
            conv,
        };
        let (kind, source) = match &self.kind {
            FieldKind::Number {
                unit,
                divisor,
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
                        invalid: None,
                    },
                ),
            ),
            FieldKind::Binary { wire, on, off } => (
                Kind::Binary,
                source(
                    wire.ty(),
                    Conv::Bool {
                        on: i64::from(*on),
                        off: i64::from(*off),
                    },
                ),
            ),
            FieldKind::Enum { wire, options } => {
                let values = self.enum_values.get_or_init(|| EnumValues {
                    labels: options.iter().map(|o| o.value.as_str()).collect(),
                    raw: options
                        .iter()
                        .map(|o| (i64::from(o.raw), o.value.as_str()))
                        .collect(),
                });
                (
                    Kind::Enum {
                        values: &values.labels,
                    },
                    source(wire.ty(), Conv::Enum(&values.raw)),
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
                    dp: self.dp,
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
        profile.features.iter().any(|field| field.mqtt_on_off && field.key == key)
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

    #[test]
    fn rejects_an_invalid_catalog_before_registering_its_profiles() {
        let mut examples: serde_json::Value =
            serde_json::from_str(include_str!("../../profiles/examples.json")).unwrap();
        examples["profiles"][0]["features"][0]["kind"]["divisor"] = serde_json::json!(0);
        assert!(Catalog::parse(&serde_json::to_vec(&examples).unwrap()).is_err());
        assert!(Catalog::parse(br#"{"version":2,"profiles":[]}"#).is_err());
    }
}
