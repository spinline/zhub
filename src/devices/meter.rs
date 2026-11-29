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
        Some(raw as f64 * self.factor(device, endpoint, cluster)?)
    }

    pub(crate) fn factor(self, device: &Device, endpoint: u8, cluster: u16) -> Option<f64> {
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
        Some(f64::from(multiplier) / f64::from(divisor))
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
    /// Threshold before applying the device's wire-to-display ratio.
    pub scaled_report_change: Option<f64>,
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
                Conv::Meter { scale, report_change: self.scaled_report_change },
                Write::No,
                self.report,
            ),
        );
        feature.endpoint = self.endpoint;
        feature
    }
}

/// Returns the Zigbee analog reporting change in wire units. Use truncation,
/// matching ZCL integer serialization, and skip requests that do not fit.
pub(crate) fn report_change(
    device: &Device, endpoint: u8, cluster: u16, ty: u8, conv: &Conv, raw_default: u64,
) -> Option<u64> {
    let Conv::Meter { scale, report_change: Some(change) } = conv else { return Some(raw_default); };
    let wire = (*change / scale.factor(device, endpoint, cluster)?).trunc();
    if !wire.is_finite() || !(0.0..i64::MAX as f64).contains(&wire) {
        return None;
    }
    let wire = wire as i64;
    crate::zcl::encode_int(ty, wire).map(|_| wire as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_report_changes_and_rejects_unknown_or_unrepresentable_thresholds() {
        let cluster = cluster::ELECTRICAL_MEASUREMENT;
        let mut device = Device::new("00:00:00:00:00:00:00:00".into(), 1);
        let conv = Conv::Meter {
            scale: Scale::Attributes { multiplier: 0x604, divisor: 0x605 },
            report_change: Some(5.0),
        };
        let change = |device: &Device, ty| report_change(device, 1, cluster, ty, &conv, 0);
        assert_eq!(change(&device, types::INT16), None);
        device.metering_factors.insert(factor_key(1, cluster, 0x604), 2);
        device.metering_factors.insert(factor_key(1, cluster, 0x605), 100);
        assert_eq!(change(&device, types::INT16), Some(250));
        assert_eq!(change(&device, types::INT8), None);
    }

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
