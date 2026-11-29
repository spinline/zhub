//! Tuya devices. Datapoint maps come from zigbee-herdsman-converters `tuya.ts`, and from
//! tuya-local where it has more detail.

use super::{EnumLabels, Shared};

use super::common;
use super::{Card, Conv, Definition, Feature, Fingerprint, Kind, Place, TimeBase, Write};
#[cfg(test)]
use super::{Source, common::numeric};
#[cfg(test)]
use crate::tuya::dp_type;
use crate::zcl::{cluster, types};

#[cfg(test)]
const fn dp(dp: u8, dp_type: u8, conv: Conv) -> Source {
    Source::Tuya { dp, dp_type, conv }
}

#[cfg(test)]
const fn tenths() -> Conv {
    Conv::Number {
        divisor: 10.0,
        invalid: None,
    }
}

#[cfg(test)]
const fn whole() -> Conv {
    Conv::Number {
        divisor: 1.0,
        invalid: None,
    }
}

const BOOL: Conv = Conv::Bool { on: 1, off: 0 };

// ---- RTI-Tek T5Z / Tuya ZWT07 wall thermostat (`_TZE200_g9a3awaj`) ----
// tuya-local: rtitek_t5z_thermostat.yaml

#[cfg(test)]
const MODES: &[(i64, &str)] = &[(0, "off"), (1, "heat")];
#[cfg(test)]
const PRESETS: &[(i64, &str)] = &[(1, "manual"), (0, "program")];
#[cfg(test)]
const WORKING_WEEK: &[(i64, &str)] = &[(0, "5_2"), (1, "6_1"), (2, "7")];

/// The previous compiled definition, kept as a regression fixture for profile migration.
#[cfg(test)]
static ZWT07: Definition = Definition {
    fingerprint: &[Fingerprint::ModelManufacturer("TS0601", "_TZE200_g9a3awaj")],
    vendor: Shared::Static("Tuya"),
    description: Shared::Static("Wall-mount thermostat"),
    name: Some(Shared::Static("Thermostat")),
    card: Card::Thermostat,
    features: Shared::Static(&[
        Feature::new(
            "temperature",
            "Local temperature",
            numeric("°C", None, None, None),
            Place::Card,
            dp(24, dp_type::VALUE, tenths()),
        )
        .describe("Current temperature measured on the device"),
        Feature::new(
            "setpoint",
            "Heating setpoint",
            Kind::Numeric {
                unit: Shared::Static("°C"),
                min: Some(5.0),
                max: Some(95.0),
                step: Some(0.5),
                range_keys: Some((Shared::Static("min_temperature"), Shared::Static("max_temperature"))),
            },
            Place::Card,
            dp(16, dp_type::VALUE, tenths()),
        )
        .describe("Temperature setpoint"),
        Feature::new(
            "system_mode",
            "System mode",
            Kind::Enum { values: EnumLabels::Static(&["off", "heat"]) },
            Place::Card,
            dp(1, dp_type::BOOL, Conv::Enum(MODES)),
        )
        .describe("Mode of this device"),
        Feature::new(
            "preset",
            "Preset",
            Kind::Enum {
                values: EnumLabels::Static(&["manual", "program"]),
            },
            Place::Card,
            dp(2, dp_type::ENUM, Conv::Enum(PRESETS)),
        )
        .describe("manual: hold the setpoint. program: follow the weekly schedule"),
        Feature::new("heating", "Running state", Kind::Binary, Place::Card, dp(36, dp_type::ENUM, BOOL))
            .read_only()
            .describe("The current running state: heating or idle"),
        Feature::new("battery", "Battery", numeric("%", None, None, None), Place::Card, dp(9, dp_type::VALUE, whole()))
            .read_only()
            .describe("Remaining battery in %"),
        Feature::new("frost", "Frost protection", Kind::Binary, Place::Config, dp(10, dp_type::BOOL, BOOL))
            .describe("Antifreeze function"),
        Feature::new("child_lock", "Child lock", Kind::Binary, Place::Config, dp(40, dp_type::BOOL, BOOL))
            .describe("Enables/disables physical input on the device"),
        Feature::new(
            "working_week",
            "Working week",
            Kind::Enum {
                values: EnumLabels::Static(&["5_2", "6_1", "7"]),
            },
            Place::Config,
            dp(31, dp_type::ENUM, Conv::Enum(WORKING_WEEK)),
        )
        .describe("How the weekly schedule splits the week: 5 workdays + 2, 6 + 1, or the same 7 days"),
        Feature::new(
            "temperature_calibration",
            "Local temperature calibration",
            numeric("°C", Some(-9.9), Some(9.9), Some(0.1)),
            Place::Config,
            dp(109, dp_type::VALUE, tenths()),
        )
        .describe("Offset to add/subtract to the local temperature"),
        Feature::new(
            "min_temperature",
            "Minimum setpoint",
            numeric("°C", Some(5.0), Some(20.0), Some(1.0)),
            Place::Config,
            dp(18, dp_type::VALUE, tenths()),
        )
        .describe("Lowest heating setpoint the thermostat accepts"),
        Feature::new(
            "max_temperature",
            "Maximum setpoint",
            numeric("°C", Some(21.0), Some(95.0), Some(1.0)),
            Place::Config,
            dp(19, dp_type::VALUE, tenths()),
        )
        .describe("Highest heating setpoint the thermostat accepts"),
        Feature::new(
            "schedule",
            "Weekly schedule",
            Kind::Schedule {
                min: 5.0,
                max: 95.0,
                step: 0.5,
            },
            Place::Config,
            Source::TuyaSchedule { dp: 67, divisor: 10.0 },
        )
        .describe("From each time on, the thermostat targets the given temperature (used in the program preset)"),
        Feature::new("fault", "Fault", numeric("", None, None, None), Place::Diagnostic, dp(45, dp_type::BITMAP, whole()))
            .read_only()
            .describe("Fault bitmap reported by the device; 0 means no fault"),
        Feature::new("product_info", "Product info", Kind::Text, Place::Diagnostic, dp(105, dp_type::STRING, Conv::Text))
            .describe("Product identifier reported by the device"),
    ]),
    binds: Shared::Static(&[]),
    time_base: TimeBase::Zigbee2000,
    tuya_time_since_2000: true,
};

// ---- Tuya TS011F Smart Plug with Energy Monitoring ----
// zigbee-herdsman-converters: tuya.ts `TS011F_plug_1`

const POWER_ON_BEHAVIOR_TUYA: &[(i64, &str)] = &[(0, "off"), (1, "on"), (2, "previous")];
const INDICATOR_MODE_TUYA: &[(i64, &str)] = &[
    (0, "off"),
    (1, "on_when_on"),
    (2, "off_when_on"),
    (3, "relay"),
    (1, "off/on"),
    (2, "on/off"),
    (3, "on"),
];

const SWITCH_TYPE_BUTTON_TUYA: &[(i64, &str)] = &[(0, "release"), (1, "press")];

pub static TS011F: Definition = Definition {
    fingerprint: &[
        Fingerprint::ModelManufacturer("TS011F", "_TZ3210_yjm8rn3i"),
        Fingerprint::ModelManufacturer("TS011F", "_TZ3210_5ct6e7ye"),
    ],
    vendor: Shared::Static("Tuya"),
    description: Shared::Static("Smart plug (with power monitoring)"),
    name: Some(Shared::Static("Smart Plug")),
    card: Card::Outlet,
    features: Shared::Static(&[
        common::ON_OFF,
        common::POWER,
        common::VOLTAGE_AC,
        common::CURRENT,
        common::ENERGY,
        common::COUNTDOWN,
        Feature::new(
            "power_on_behavior",
            "Power-on behavior",
            Kind::Enum {
                values: EnumLabels::Static(&["off", "on", "previous"]),
            },
            Place::Config,
            common::attr(
                cluster::ON_OFF,
                0x8002,
                types::ENUM8,
                Conv::Enum(POWER_ON_BEHAVIOR_TUYA),
                Write::Attribute,
                None,
            ),
        )
        .describe("Controls the behavior when the device is powered on after power loss"),
        Feature::new(
            "indicator_mode",
            "Indicator mode",
            Kind::Enum {
                values: EnumLabels::Static(&["off", "on_when_on", "off_when_on", "relay"]),
            },
            Place::Config,
            common::attr(
                cluster::ON_OFF,
                0x8001,
                types::ENUM8,
                Conv::Enum(INDICATOR_MODE_TUYA),
                Write::Attribute,
                None,
            ),
        )
        .describe("LED indicator mode"),
        Feature::new(
            "child_lock",
            "Child lock",
            Kind::Binary,
            Place::Config,
            common::attr(cluster::ON_OFF, 0x8000, types::BOOL, BOOL, Write::Attribute, None),
        )
        .describe("Enables/disables physical switch button"),
        Feature::new(
            "switch_type_button",
            "Switch type button",
            Kind::Enum {
                values: EnumLabels::Static(&["release", "press"]),
            },
            Place::Config,
            common::attr(
                cluster::TUYA_SWITCH,
                0xD030,
                types::ENUM8,
                Conv::Enum(SWITCH_TYPE_BUTTON_TUYA),
                Write::Attribute,
                None,
            ),
        )
        .describe("Determines when the physical button actuates (on press or on release)"),
        common::IDENTIFY,
    ]),
    binds: Shared::Static(&[cluster::ELECTRICAL_MEASUREMENT, cluster::METERING]),
    time_base: TimeBase::Zigbee2000,
    tuya_time_since_2000: false,
};

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{Access, features};
    use crate::store::Device;
    use crate::tuya::Datapoint;
    use serde_json::json;

    fn thermostat() -> Device {
        let mut device = Device::new("a4:c1:38:dd:3d:d3:35:0b".into(), 0x254a);
        device.model = Some("TS0601".into());
        device.manufacturer = Some("_TZE200_g9a3awaj".into());
        device
    }

    #[test]
    fn bundled_thermostat_preserves_feature_metadata_and_datapoint_encoding() {
        let device = thermostat();
        let profile = crate::devices::definition(&device).unwrap();
        assert_eq!(profile.name, ZWT07.name);
        assert_eq!(profile.card, ZWT07.card);
        assert_eq!(profile.tuya_time_since_2000, ZWT07.tuya_time_since_2000);
        assert_eq!(json!(profile.features), json!(ZWT07.features));
        for (new, old) in profile.features.iter().zip(ZWT07.features.iter()) {
            match (&new.source, &old.source) {
                (Source::Tuya { dp, dp_type, .. }, Source::Tuya { dp: old_dp, dp_type: old_type, .. }) => {
                    assert_eq!((dp, dp_type), (old_dp, old_type), "{}", new.key);
                    for raw in [-55, 0, 1, 2, 225] {
                        assert_eq!(new.decode_int(raw), old.decode_int(raw), "{}", new.key);
                    }
                    for value in [json!(22.5), json!(true), json!("heat"), json!("program"), json!("6_1")] {
                        assert_eq!(new.encode(&value).ok(), old.encode(&value).ok(), "{}", new.key);
                    }
                }
                (Source::TuyaSchedule { dp, divisor }, Source::TuyaSchedule { dp: old_dp, divisor: old_divisor }) => {
                    assert_eq!((dp, divisor), (old_dp, old_divisor));
                }
                _ => panic!("changed source for {}", new.key),
            }
        }
    }

    fn plug() -> Device {
        let mut device = Device::new("a4:c1:38:0b:b5:a1:e5:c1".into(), 0xafc0);
        device.model = Some("TS011F".into());
        device.manufacturer = Some("_TZ3210_yjm8rn3i".into());
        device
    }

    #[test]
    fn ts011f_is_found_and_has_plug_features() {
        let device = plug();
        let def = crate::devices::definition(&device).unwrap();
        assert_eq!(def.vendor, "Tuya");
        assert_eq!(def.card, Card::Outlet);
        let keys: Vec<_> = features(&device).iter().map(|f| f.key.to_string()).collect();
        assert_eq!(
            keys,
            ["on", "power", "voltage", "current", "energy", "countdown", "power_on_behavior", "indicator_mode", "child_lock", "switch_type_button", "identify"]
        );
    }

    #[test]
    fn ts011f_requires_matching_model_and_manufacturer() {
        let mut device = plug();
        device.manufacturer = None;
        assert!(crate::devices::definition(&device).is_none());
        device.manufacturer = Some("_TZ3210_5ct6e7ye".into());
        assert!(crate::devices::definition(&device).is_some());
        device.model = Some("Other".into());
        assert!(crate::devices::definition(&device).is_none());
    }

    fn decode(dp: &Datapoint) -> Option<(&'static str, serde_json::Value)> {
        let feature = ZWT07.features.iter().find(|f| f.matches_dp(dp.id))?;
        let Source::Tuya { ref conv, .. } = feature.source else {
            return None;
        };
        let value = match dp.as_int() {
            Some(raw) => conv.decode_int(raw),
            None => conv.decode_text(&String::from_utf8_lossy(&dp.data)),
        }?;
        match &feature.key { Shared::Static(key) => Some((*key, value)), Shared::Owned(_) => unreachable!() }
    }

    /// Real replies of the thermostat to DATA_QUERY (from the zhub log)
    #[test]
    fn decodes_observed_datapoints() {
        let observed = [
            (Datapoint { id: 24, ty: 2, data: vec![0, 0, 0, 213] }, "temperature", json!(21.3)),
            (Datapoint { id: 1, ty: 1, data: vec![1] }, "system_mode", json!("heat")),
            (Datapoint { id: 2, ty: 4, data: vec![0] }, "preset", json!("program")),
            (Datapoint { id: 36, ty: 4, data: vec![1] }, "heating", json!(true)),
            (Datapoint { id: 109, ty: 2, data: vec![0, 0, 0, 0] }, "temperature_calibration", json!(0.0)),
            (Datapoint { id: 31, ty: 4, data: vec![0] }, "working_week", json!("5_2")),
            (Datapoint { id: 40, ty: 1, data: vec![1] }, "child_lock", json!(true)),
            (Datapoint { id: 45, ty: 5, data: vec![0] }, "fault", json!(0.0)),
            (Datapoint { id: 19, ty: 2, data: vec![0, 0, 0x01, 0xf4] }, "max_temperature", json!(50.0)),
            (Datapoint { id: 18, ty: 2, data: vec![0, 0, 0, 0x32] }, "min_temperature", json!(5.0)),
            (Datapoint { id: 9, ty: 2, data: vec![0, 0, 0, 0x63] }, "battery", json!(99.0)),
            (Datapoint { id: 105, ty: 3, data: b"zt3l-t5\0".to_vec() }, "product_info", json!("zt3l-t5")),
        ];
        for (dp, key, value) in observed {
            assert_eq!(decode(&dp), Some((key, value)), "DP {}", dp.id);
        }
    }

    #[test]
    fn setpoint_respects_reported_limits() {
        let mut device = thermostat();
        let setpoint = features(&device).into_iter().find(|f| f.key == "setpoint").unwrap();
        assert!(setpoint.validate(&device, json!(60.0)).is_ok());
        device.state.insert("max_temperature".into(), json!(50.0));
        assert!(setpoint.validate(&device, json!(60.0)).is_err());
    }

    #[test]
    fn heating_and_battery_are_read_only() {
        for key in ["heating", "battery", "fault", "product_info"] {
            let feature = ZWT07.features.iter().find(|f| f.key == key).unwrap();
            assert_eq!(feature.access, Access::Read, "{key}");
        }
    }
}
