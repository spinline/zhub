//! Scaling for standard single-phase Electrical Measurement and Metering attributes.

use serde::Deserialize;

use super::{Conv, Feature, Place, Report, Write, common};
use crate::{
    store::Device,
    zcl::{cluster, types},
};

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
#[serde(deny_unknown_fields)]
pub(super) struct Ratio {
    pub multiplier: u32,
    pub divisor: u32,
}

#[derive(Debug, Clone, Copy)]
#[cfg_attr(test, derive(PartialEq))]
pub(crate) enum Scale {
    Fixed { multiplier: u32, divisor: u32 },
    Attributes { multiplier: u16, divisor: u16 },
}

impl Scale {
    pub(crate) fn attributes(self) -> Option<[u16; 2]> {
        match self {
            Self::Attributes {
                multiplier,
                divisor,
            } => Some([multiplier, divisor]),
            Self::Fixed { .. } => None,
        }
    }

    pub(crate) fn decode(
        self,
        device: &Device,
        endpoint: u8,
        cluster: u16,
        raw: i64,
    ) -> Option<f64> {
        let (multiplier, divisor) = match self {
            Self::Fixed {
                multiplier,
                divisor,
            } => (multiplier, divisor),
            Self::Attributes {
                multiplier,
                divisor,
            } => (
                *device
                    .metering_factors
                    .get(&factor_key(endpoint, cluster, multiplier))?,
                *device
                    .metering_factors
                    .get(&factor_key(endpoint, cluster, divisor))?,
            ),
        };
        if multiplier == 0 || divisor == 0 {
            return None;
        }
        Some(raw as f64 * (f64::from(multiplier) / f64::from(divisor)))
    }
}

pub(crate) fn factor_key(endpoint: u8, cluster: u16, attr: u16) -> u64 {
    (u64::from(endpoint) << 32) | (u64::from(cluster) << 16) | u64::from(attr)
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Quantity {
    Power,
    Voltage,
    Current,
    Energy,
    AcFrequency,
    PowerFactor,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Measurement {
    pub quantity: Quantity,
    pub endpoint: Option<u8>,
    pub fixed: Option<Ratio>,
    pub report: Option<Report>,
}

impl Measurement {
    pub(super) fn feature(&self) -> Feature {
        let group = cluster::ELECTRICAL_MEASUREMENT;
        let (key, label, unit, cluster, attr, ty, factors) = match self.quantity {
            Quantity::Power => (
                "power",
                "Power",
                "W",
                group,
                0x050b,
                types::INT16,
                [0x0604, 0x0605],
            ),
            Quantity::Voltage => (
                "voltage",
                "Voltage",
                "V",
                group,
                0x0505,
                types::UINT16,
                [0x0600, 0x0601],
            ),
            Quantity::Current => (
                "current",
                "Current",
                "A",
                group,
                0x0508,
                types::UINT16,
                [0x0602, 0x0603],
            ),
            Quantity::Energy => (
                "energy",
                "Energy",
                "kWh",
                cluster::METERING,
                0,
                types::UINT48,
                [0x0301, 0x0302],
            ),
            Quantity::AcFrequency => (
                "ac_frequency",
                "Frequency",
                "Hz",
                group,
                0x0300,
                types::UINT16,
                [0x0400, 0x0401],
            ),
            Quantity::PowerFactor => (
                "power_factor",
                "Power factor",
                "",
                group,
                0x0510,
                types::INT8,
                [0, 0],
            ),
        };
        let scale = match (self.fixed, self.quantity) {
            (Some(ratio), _) => Scale::Fixed {
                multiplier: ratio.multiplier,
                divisor: ratio.divisor,
            },
            (None, Quantity::PowerFactor) => Scale::Fixed {
                multiplier: 1,
                divisor: 100,
            },
            (None, _) => Scale::Attributes {
                multiplier: factors[0],
                divisor: factors[1],
            },
        };
        let mut feature = Feature::new(
            key,
            label,
            common::numeric(unit, None, None, None),
            Place::Card,
            common::attr(
                cluster,
                attr,
                ty,
                Conv::Meter(scale),
                Write::No,
                self.report,
            ),
        );
        feature.endpoint = self.endpoint;
        feature
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_are_endpoint_local_and_zero_never_yields_measurements() {
        let cluster = cluster::METERING;
        let mut device = Device::new("00:00:00:00:00:00:00:00".into(), 1);
        let scale = Scale::Attributes {
            multiplier: 0x301,
            divisor: 0x302,
        };
        device
            .metering_factors
            .insert(factor_key(1, cluster, 0x301), 2);
        device
            .metering_factors
            .insert(factor_key(2, cluster, 0x302), 100);
        assert_eq!(scale.decode(&device, 1, cluster, 1234), None);
        device
            .metering_factors
            .insert(factor_key(1, cluster, 0x302), 100);
        assert_eq!(scale.decode(&device, 1, cluster, 1234), Some(24.68));
        device
            .metering_factors
            .insert(factor_key(1, cluster, 0x302), 0);
        assert_eq!(scale.decode(&device, 1, cluster, 1234), None);
    }
}
