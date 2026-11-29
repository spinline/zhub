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
    Identify,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct ColorTemperature {
    #[serde(default)]
    startup: bool,
    min: u16,
    max: u16,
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
            Self::OnOff {
                power_on_behavior,
                description,
                report,
            } => append_switch(
                features,
                *power_on_behavior,
                *report,
                description.as_deref(),
            ),
            Self::Light {
                brightness,
                effect,
                color_temp,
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
                    features.push(
                        Feature::new(
                            "effect",
                            "Effect",
                            Kind::Enum {
                                values: EnumLabels::Static(&[
                                    "blink",
                                    "breathe",
                                    "okay",
                                    "channel_change",
                                    "finish_effect",
                                    "stop_effect",
                                ]),
                            },
                            Place::Config,
                            Source::Command(Command::StandardEffect),
                        )
                        .describe("Trigger a standard Zigbee light effect"),
                    );
                }
                if let Some(config) = color_temp {
                    if config.startup {
                        const PREVIOUS: &[Preset] = &[Preset {
                            name: "previous",
                            raw: 65535,
                            description: "Use previous value",
                        }];
                        features.push(common::color_temp_startup(
                            config.min.into(),
                            config.max.into(),
                            PREVIOUS,
                        ));
                    }
                    features.extend([
                        configure_report(
                            common::color_temp(config.min.into(), config.max.into(), &[]),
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
            Self::Identify => features.push(common::IDENTIFY),
        }
    }

    pub(super) fn validate(&self) -> Result<()> {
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
                    config.min > 0 && config.min <= config.max && config.max <= 0xfeff,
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
