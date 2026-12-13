//! Data-driven composition of the hub's existing ZCL features.
use anyhow::{Result, ensure};
use serde::Deserialize;

use super::{
    Command, Conv, EnumLabels, Feature, Kind, Place, Preset, Report, Shared, Source, Write, common,
};
use crate::zcl::types;

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub(super) enum NativeExtend {
    OnOff {
        #[serde(default)]
        tuya_countdown: bool,
        #[serde(default)]
        power_on_behavior: bool,
        description: Option<String>,
        report: Option<Report>,
    },
    RelayBank {
        #[serde(default)]
        tuya_countdown: bool,
        endpoints: std::collections::BTreeMap<String, u8>,
        #[serde(default)]
        power_on_behavior: bool,
        description: Option<String>,
        report: Option<Report>,
    },
    Light {
        #[serde(default)]
        brightness: bool,
        #[serde(default)]
        effect: bool,
        color_temp: Option<ColorTemperature>,
        color: Option<crate::light_color::Capabilities>,
        color_report: Option<Report>,
        #[serde(default)]
        power_on_behavior: bool,
        on_off_report: Option<Report>,
        brightness_report: Option<Report>,
        minimum_brightness: Option<u8>,
    },
    Temperature {
        report: Option<Report>,
    },
    Humidity {
        report: Option<Report>,
    },
    Battery {
        report: Option<Report>,
    },
    Occupancy {
        report: Option<Report>,
    },
    Illuminance {
        report: Option<Report>,
    },
    IasZone {
        zone_type: String,
        flags: Vec<ZoneFlag>,
        endpoint: Option<u8>,
        #[serde(default)]
        invert_alarm: bool,
        #[serde(default)]
        notification_only: bool,
        #[serde(default)]
        hidden_flags: Vec<ZoneFlag>,
        legacy_battery: Option<LegacyIasBattery>,
        report: Option<Report>,
    },
    ElectricityMeter {
        measurements: Vec<super::meter::Measurement>,
    },
    RemoteOnOff(super::remote::OnOffRemote),
    PhilipsEffects {
        #[serde(default)]
        color: bool,
        #[serde(default)]
        gradient: bool,
    },
    HueWhite { color_temp_min: Option<u16> },
    HueWallSwitch,
    IkeaLightConfig {
        #[serde(default)]
        color_options: bool,
    },
    Identify,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct LegacyIasBattery {
    percentage: bool,
    voltage: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ZoneFlag {
    #[serde(rename = "alarm_1")]
    Alarm1,
    #[serde(rename = "alarm_2")]
    Alarm2,
    Tamper,
    BatteryLow,
    SupervisionReports,
    RestoreReports,
    Trouble,
    AcStatus,
    Test,
    BatteryDefect,
}

impl ZoneFlag {
    fn bit(self) -> u32 {
        match self {
            Self::Alarm1 => 0,
            Self::Alarm2 => 1,
            Self::Tamper => 2,
            Self::BatteryLow => 3,
            Self::SupervisionReports => 4,
            Self::RestoreReports => 5,
            Self::Trouble => 6,
            Self::AcStatus => 7,
            Self::Test => 8,
            Self::BatteryDefect => 9,
        }
    }
    fn key(self) -> &'static str {
        match self {
            Self::Alarm1 => "alarm_1",
            Self::Alarm2 => "alarm_2",
            Self::Tamper => "tamper",
            Self::BatteryLow => "battery_low",
            Self::SupervisionReports => "supervision_reports",
            Self::RestoreReports => "restore_reports",
            Self::Trouble => "trouble",
            Self::AcStatus => "ac_status",
            Self::Test => "test",
            Self::BatteryDefect => "battery_defect",
        }
    }
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ColorTemperature {
    #[serde(default)]
    startup: bool,
    min: Option<u16>,
    max: Option<u16>,
    report: Option<Report>,
}

fn configure_report(mut feature: Feature, config: Option<Report>) -> Feature {
    if let Source::Attr { ref mut report, .. } = feature.source {
        *report = config;
    }
    feature
}

fn append_switch(
    features: &mut Vec<Feature>,
    power_on_behavior: bool,
    report: Option<Report>,
    description: Option<&str>,
) {
    let mut on = configure_report(common::ON_OFF, report);
    if let Some(description) = description {
        on.description = Shared::owned(description.to_owned());
    }
    features.push(on);
    if power_on_behavior {
        features.push(configure_report(common::POWER_ON_BEHAVIOR, None));
    }
}

impl NativeExtend {
    pub(super) fn append(&self, features: &mut Vec<Feature>) {
        match self {
            Self::OnOff { power_on_behavior, description, report, tuya_countdown } => {
                append_switch(features, *power_on_behavior, *report, description.as_deref());
                if *tuya_countdown { features.push(common::COUNTDOWN); }
            }
            Self::RelayBank { endpoints, power_on_behavior, description, report, tuya_countdown } => {
                for (name, &endpoint) in endpoints {
                    let start = features.len();
                    append_switch(features, *power_on_behavior, *report, description.as_deref());
                    if *tuya_countdown { features.push(common::COUNTDOWN); }
                    for feature in &mut features[start..] {
                        let key = if feature.key == "on" { "state" } else { feature.key.as_str() };
                        feature.key = Shared::owned(format!("{key}_{name}"));
                        feature.label = Shared::owned(format!("{} ({name})", feature.label));
                        feature.endpoint = Some(endpoint);
                    }
                }
            }
            Self::Light {
                brightness,
                effect,
                color_temp,
                color,
                color_report,
                power_on_behavior,
                on_off_report,
                brightness_report,
                minimum_brightness,
            } => {
                append_switch(features, *power_on_behavior, *on_off_report, None);
                if *brightness {
                    features.push(configure_report(
                        common::brightness(minimum_brightness.unwrap_or(1).into()),
                        *brightness_report,
                    ));
                }
                if *effect {
                    let values = if color.is_some() {
                        &["blink","breathe","okay","channel_change","finish_effect","stop_effect","colorloop","stop_colorloop"][..]
                    } else {
                        &["blink","breathe","okay","channel_change","finish_effect","stop_effect"][..]
                    };
                    features.push(
                        Feature::new(
                            "effect",
                            "Effect",
                            Kind::Enum {
                                values: EnumLabels::Static(values),
                            },
                            Place::Config,
                            Source::Command(if color.is_some() { Command::StandardColorEffect } else { Command::StandardEffect }),
                        )
                        .describe("Trigger a standard Zigbee light effect"),
                    );
                }
                if let Some(color) = color {
                    let mut append = |key, attr, ty, report| {
                        features.push(Feature::new(key, key, common::numeric("", None, None, None), Place::Hidden,
                            common::attr(crate::zcl::cluster::COLOR, attr, ty, common::number(1.0, None), Write::No, report)));
                    };
                    append("color_mode", 8, types::ENUM8, None);
                    if color.xy {
                        append("color_x", 3, types::UINT16, *color_report);
                        append("color_y", 4, types::UINT16, *color_report);
                    }
                    if color.hs {
                        let (hue, ty) = if color.enhanced_hue { (0x4000,types::UINT16) } else { (0,types::UINT8) };
                        append("color_hue", hue, ty, *color_report);
                        append("color_saturation", 1, types::UINT8, *color_report);
                    }
                    if color.apply_red_fix {
                        append("color_red_fix", 0x400a, types::BITMAP16, None);
                    }
                    features.push(Feature::new("color_options", "Color options", common::numeric("",Some(0.0),Some(1.0),None),
                        Place::Hidden, common::attr(crate::zcl::cluster::COLOR, 0x000f, types::BITMAP8,
                            common::number(1.0,None), Write::Attribute,None)));
                }
                if let Some(config) = color_temp {
                    let min = config.min.unwrap_or(150).into();
                    let max = config.max.unwrap_or(500).into();
                    let use_device_range = |mut feature: Feature| {
                        if config.min.is_none() {
                            super::common::use_reported_color_temp_range(&mut feature);
                        }
                        feature
                    };
                    if config.startup {
                        const PREVIOUS: &[Preset] = &[Preset {
                            name: "previous",
                            raw: 65535,
                            description: "Use previous value",
                        }];
                        features.push(use_device_range(common::color_temp_startup(min, max, PREVIOUS)));
                    }
                    features.extend([
                        configure_report(
                            use_device_range(common::color_temp(min, max, &[])),
                            config.report,
                        ),
                        common::COLOR_TEMP_MIN,
                        common::COLOR_TEMP_MAX,
                    ]);
                }
            }
            Self::Temperature { report } => {
                features.push(configure_report(common::TEMPERATURE, *report))
            }
            Self::Humidity { report } => features.push(configure_report(common::HUMIDITY, *report)),
            Self::Battery { report } => features.push(configure_report(common::BATTERY, *report)),
            Self::Occupancy { report } => {
                features.push(configure_report(common::OCCUPANCY, *report))
            }
            Self::Illuminance { report } => features.push(
                Feature::new(
                    "illuminance",
                    "Illuminance",
                    Kind::Numeric {
                        unit: Shared::Static("lx"),
                        min: None,
                        max: None,
                        step: None,
                        range_keys: None,
                    },
                    Place::Card,
                    common::attr(
                        0x0400,
                        0,
                        types::UINT16,
                        Conv::Illuminance,
                        Write::No,
                        *report,
                    ),
                )
                .describe("Measured illuminance. 0 = too low to be measured"),
            ),
            Self::IasZone {
                zone_type,
                flags,
                endpoint,
                invert_alarm,
                notification_only,
                hidden_flags,
                legacy_battery,
                report,
            } => {
                let both = flags.contains(&ZoneFlag::Alarm1) && flags.contains(&ZoneFlag::Alarm2);
                let invert = (zone_type == "contact") ^ *invert_alarm;
                for (index, flag) in flags.iter().enumerate() {
                    let alarm = flag.bit() < 2;
                    let mut feature = Feature::new(
                        flag.key(),
                        flag.key(),
                        Kind::Binary,
                        if hidden_flags.contains(flag) {
                            Place::Hidden
                        } else if alarm {
                            Place::Card
                        } else {
                            Place::Diagnostic
                        },
                        common::attr(
                            crate::zcl::cluster::IAS_ZONE,
                            2,
                            types::BITMAP16,
                            if *notification_only {
                                Conv::IasNotificationBit {
                                    bit: flag.bit(),
                                    inverted: alarm && invert,
                                    power_config_alarm: *flag == ZoneFlag::BatteryLow && legacy_battery.is_some(),
                                }
                            } else if alarm && invert {
                                Conv::InvertedBit(flag.bit())
                            } else {
                                Conv::Bit(flag.bit())
                            },
                            Write::No,
                            if index == 0 { *report } else { None },
                        ),
                    );
                    if alarm && zone_type != "generic" {
                        feature.key = Shared::owned(if both {
                            format!("{}_{}", zone_type, flag.key())
                        } else {
                            zone_type.clone()
                        });
                        feature.label = feature.key.clone();
                    }
                    feature.endpoint = *endpoint;
                    features.push(feature);
                }
                if let Some(battery) = legacy_battery {
                    for (key, label, unit, attr, divisor, visible) in [
                        ("battery", "Battery", "%", 0x21, 2.0, battery.percentage),
                        ("voltage", "Voltage", "mV", 0x20, 0.01, battery.voltage),
                    ] {
                        features.push(Feature::new(key, label, common::numeric(unit, None, None, None),
                            if visible { Place::Diagnostic } else { Place::Hidden },
                            common::attr(crate::zcl::cluster::POWER_CONFIG, attr, types::UINT8,
                                common::number(divisor, Some(255)), Write::No, None)));
                    }
                }
            }
            Self::ElectricityMeter { measurements } => {
                features.extend(measurements.iter().map(super::meter::Measurement::feature))
            }
            Self::RemoteOnOff(remote) => features.push(remote.feature()),
            Self::PhilipsEffects { color, gradient } => {
                features.push(super::philips::effect_feature(*color));
                if *gradient {
                    features.push(super::philips::gradient_scene_feature());
                    features.push(Feature::new("gradient", "Gradient", Kind::Text, Place::Hidden, Source::Command(Command::HueGradient)));
                }
                features.push(Feature::new("philips_raw", "Philips effect report", Kind::Text, Place::Hidden,
                    Source::Attr { cluster:0xfc03,attr:2,ty:0x41,conv:Conv::Text,write:Write::No,report:None,manufacturer:Some(0x100b) }));
            }
            Self::HueWhite { color_temp_min } =>
                features.extend_from_slice(super::philips::white_features(*color_temp_min)),
            Self::HueWallSwitch => features.extend_from_slice(super::philips::WALL_SWITCH_FEATURES),
            Self::IkeaLightConfig { color_options } => {
                features.extend([
                    common::level_config::EXECUTE_IF_OFF,
                    common::level_config::CURRENT_LEVEL_STARTUP,
                ]);
                if *color_options {
                    features.push(Feature::new("color_options", "Color options", common::numeric("", Some(0.0), Some(1.0), None),
                        Place::Hidden, common::attr(crate::zcl::cluster::COLOR, 0x000f, types::BITMAP8,
                            common::number(1.0, None), Write::Attribute, None)));
                }
            }
            Self::Identify => features.push(common::IDENTIFY),
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
        if let Self::HueWhite { color_temp_min: Some(minimum) } = self {
            ensure!(matches!(minimum, 153 | 222), "unsupported Hue White Ambiance temperature range");
        }
        if let Self::Light { color, color_report, .. } = self {
            ensure!(color_report.is_none() || color.is_some(), "color reporting needs a color definition");
            if let Some(color) = color {
                ensure!(color.enabled() && (!color.enhanced_hue || color.hs) && (!color.apply_red_fix || color.xy),
                    "invalid light color capabilities");
            }
        }
        if let Self::RemoteOnOff(remote) = self { remote.validate()?; }
        if let Self::IasZone {
            zone_type,
            flags,
            endpoint,
            notification_only,
            hidden_flags,
            legacy_battery,
            report,
            ..
        } = self
        {
            ensure!(
                matches!(
                    zone_type.as_str(),
                    "generic"
                        | "contact"
                        | "occupancy"
                        | "water_leak"
                        | "smoke"
                        | "carbon_monoxide"
                        | "vibration"
                ),
                "unsupported IAS zone type"
            );
            ensure!(
                !flags.is_empty() && flags.len() <= 10,
                "IAS zone requires one to ten flags"
            );
            ensure!(
                flags
                    .iter()
                    .enumerate()
                    .all(|(i, flag)| !flags[..i].contains(flag)),
                "duplicate IAS flag"
            );
            ensure!(flags.iter().all(|flag| flag.bit() < 4 || zone_type == "smoke"),
                "extended IAS status flags require a smoke zone");
            ensure!(hidden_flags.iter().enumerate().all(|(i, flag)| flags.contains(flag) && !hidden_flags[..i].contains(flag)),
                "unknown or duplicate hidden IAS flag");
            ensure!(!notification_only || report.is_none(), "notification-only IAS zone cannot configure attribute reporting");
            ensure!(legacy_battery.is_none() || (*notification_only && endpoint.is_none() && flags.contains(&ZoneFlag::BatteryLow)),
                "legacy IAS battery requires a notification-only battery-low flag without an endpoint filter");
            ensure!(
                endpoint.is_none_or(|id| (1..=240).contains(&id)),
                "invalid IAS endpoint"
            );
        }
        if let Self::RelayBank { endpoints, description, .. } = self {
            let mut ids = std::collections::BTreeSet::new();
            ensure!(
                (1..=12).contains(&endpoints.len()) && endpoints.iter().all(|(name, &id)| {
                    (1..=24).contains(&name.len()) && name.as_bytes()[0].is_ascii_alphanumeric()
                        && name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
                        && (1..=240).contains(&id) && ids.insert(id)
                }),
                "invalid relay endpoint mapping"
            );
            ensure!(description.as_ref().is_none_or(|text| !text.trim().is_empty()), "invalid relay description");
        }
        if let Self::ElectricityMeter { measurements } = self {
            ensure!(
                (1..=6).contains(&measurements.len()),
                "electricity meter requires one to six measurements"
            );
            for measurement in measurements {
                ensure!(
                    measurement.scaled_report_change.is_none_or(|change| change.is_finite() && change >= 0.0 && measurement.report.is_some()),
                    "invalid scaled meter reporting"
                );
                ensure!(
                    measurement
                        .endpoint
                        .is_none_or(|id| (1..=240).contains(&id)),
                    "invalid meter endpoint"
                );
                ensure!(
                    measurement
                        .fixed
                        .is_none_or(|ratio| ratio.multiplier > 0 && ratio.divisor > 0),
                    "zero fixed scale"
                );
            }
        }
        if let Self::Light {
            brightness,
            color_temp,
            brightness_report,
            minimum_brightness,
            ..
        } = self
        {
            ensure!(
                *brightness || brightness_report.is_none(),
                "brightness reporting requires brightness"
            );
            ensure!(
                minimum_brightness.is_none_or(|value| *brightness && (1..=254).contains(&value)),
                "invalid minimum brightness"
            );
            if let Some(config) = color_temp {
                ensure!(
                    match (config.min, config.max) {
                        (None, None) => true,
                        (Some(min), Some(max)) => min > 0 && min <= max && max <= 0xfeff,
                        _ => false,
                    },
                    "invalid color temperature limits"
                );
            }
        }
        ensure!(
            !matches!(self, Self::OnOff {description: Some(text), ..} if text.trim().is_empty()),
            "empty on/off description"
        );
        Ok(())
    }
}
