//! Bounded numeric conversions for catalog attributes and datapoints.
use anyhow::{Result, ensure};
use serde::Deserialize;

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Operation {
    Scale {
        multiply: f64,
        divide: f64,
        offset: f64,
    },
    Bits {
        offset: u8,
        width: u8,
    },
    Signed {
        width: u8,
    },
    /// Replace the current value on an exact match. Null discards the report.
    IfEqual {
        value: f64,
        then: Option<f64>,
    },
    OffsetAbove {
        threshold: f64,
        offset: f64,
    },
    RequireRange {
        min: f64,
        max: f64,
    },
}

pub(super) fn validate(operations: &[Operation]) -> Result<()> {
    ensure!(
        (1..=8).contains(&operations.len()),
        "transforms require one to eight operations"
    );
    for operation in operations {
        match *operation {
            Operation::Scale {
                multiply,
                divide,
                offset,
            } => ensure!(
                multiply.is_finite() && divide.is_finite() && divide != 0.0 && offset.is_finite(),
                "invalid scale transform"
            ),
            Operation::Bits { offset, width } => ensure!(
                width > 0 && u16::from(offset) + u16::from(width) <= 48,
                "invalid bitfield transform"
            ),
            Operation::Signed { width } => {
                ensure!((1..=48).contains(&width), "invalid signed transform width")
            }
            Operation::IfEqual { value, then } => ensure!(
                value.is_finite() && then.is_none_or(f64::is_finite),
                "invalid conditional transform"
            ),
            Operation::OffsetAbove { threshold, offset } => ensure!(
                threshold.is_finite() && offset.is_finite(),
                "invalid conditional offset"
            ),
            Operation::RequireRange { min, max } => ensure!(
                min.is_finite() && max.is_finite() && min <= max,
                "invalid decode range"
            ),
        }
    }
    Ok(())
}

fn integer(value: f64) -> Option<i64> {
    (value.fract() == 0.0 && value.abs() <= (1_i64 << 48) as f64).then(|| value as i64)
}

pub(super) fn decode(operations: &[Operation], raw: i64) -> Option<f64> {
    let mut value = raw as f64;
    for operation in operations {
        value = match *operation {
            Operation::Scale {
                multiply,
                divide,
                offset,
            } => value * multiply / divide + offset,
            Operation::Bits { offset, width } => {
                ((integer(value)? >> offset) & ((1_i64 << width) - 1)) as f64
            }
            Operation::Signed { width } => {
                let sign = 1_i64 << (width - 1);
                let range = sign << 1;
                let raw = integer(value)?;
                if !(-sign..range).contains(&raw) {
                    return None;
                }
                (if raw >= sign { raw - range } else { raw }) as f64
            }
            Operation::IfEqual {
                value: condition,
                then,
            } if value == condition => then?,
            Operation::IfEqual { .. } => value,
            Operation::OffsetAbove { threshold, offset } if value > threshold => value + offset,
            Operation::OffsetAbove { .. } => value,
            Operation::RequireRange { min, max } => (min..=max).contains(&value).then_some(value)?,
        };
        if !value.is_finite() {
            return None;
        }
    }
    Some(value)
}

#[derive(Debug, Clone, Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
#[serde(tag = "op", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum EncodeOperation {
    InverseScale {
        multiply: f64,
        divide: f64,
        offset: f64,
    },
    Round {
        mode: Rounding,
    },
    SignedBits {
        width: u8,
    },
    /// Insert into an explicit constant word. Never merge with guessed device state.
    MergeBits {
        base: u64,
        offset: u8,
        width: u8,
    },
    /// Null rejects a matched input.
    IfEqual {
        value: f64,
        then: Option<f64>,
    },
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[cfg_attr(test, derive(PartialEq))]
#[serde(rename_all = "snake_case")]
pub(crate) enum Rounding {
    Nearest,
    Floor,
    Ceil,
    Truncate,
}

pub(super) fn validate_encode(operations: &[EncodeOperation]) -> Result<()> {
    ensure!(
        (1..=8).contains(&operations.len()),
        "encode requires one to eight operations"
    );
    for operation in operations {
        match *operation {
            EncodeOperation::InverseScale {
                multiply,
                divide,
                offset,
            } => ensure!(
                multiply.is_finite()
                    && multiply != 0.0
                    && divide.is_finite()
                    && divide != 0.0
                    && offset.is_finite(),
                "invalid inverse scale"
            ),
            EncodeOperation::SignedBits { width } => {
                ensure!((1..=48).contains(&width), "invalid signed width")
            }
            EncodeOperation::MergeBits {
                base,
                offset,
                width,
            } => ensure!(
                base < (1_u64 << 48) && width > 0 && u16::from(offset) + u16::from(width) <= 48,
                "invalid bitfield write"
            ),
            EncodeOperation::IfEqual { value, then } => ensure!(
                value.is_finite() && then.is_none_or(f64::is_finite),
                "invalid conditional encode"
            ),
            EncodeOperation::Round { .. } => {}
        }
    }
    Ok(())
}

pub(super) fn encode(operations: &[EncodeOperation], input: f64) -> Result<i64> {
    use anyhow::Context;
    let mut value = input;
    for operation in operations {
        ensure!(value.is_finite(), "non-finite encode value");
        value = match *operation {
            EncodeOperation::InverseScale {
                multiply,
                divide,
                offset,
            } => (value - offset) * divide / multiply,
            EncodeOperation::Round { mode } => match mode {
                Rounding::Nearest => value.round(),
                Rounding::Floor => value.floor(),
                Rounding::Ceil => value.ceil(),
                Rounding::Truncate => value.trunc(),
            },
            EncodeOperation::SignedBits { width } => {
                let raw = integer(value).context("signed encoding requires an integer")?;
                let sign = 1_i64 << (width - 1);
                ensure!((-sign..sign).contains(&raw), "signed write overflow");
                (raw & ((sign << 1) - 1)) as f64
            }
            EncodeOperation::MergeBits {
                base,
                offset,
                width,
            } => {
                let raw = integer(value).context("bitfield encoding requires an integer")?;
                let mask = (1_u64 << width) - 1;
                ensure!(raw >= 0 && raw as u64 <= mask, "bitfield write overflow");
                ((base & !(mask << offset)) | ((raw as u64) << offset)) as f64
            }
            EncodeOperation::IfEqual {
                value: condition,
                then,
            } if condition == value => then.context("value rejected by encode condition")?,
            EncodeOperation::IfEqual { .. } => value,
        };
    }
    integer(value).context("encode did not produce a bounded integer")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_range_includes_endpoints_and_discards_outside_values() {
        let range = [Operation::RequireRange { min: 0.0, max: 10000.0 }];
        validate(&range).unwrap();
        assert_eq!(decode(&range, -1), None);
        assert_eq!(decode(&range, 0), Some(0.0));
        assert_eq!(decode(&range, 10000), Some(10000.0));
        assert_eq!(decode(&range, 10001), None);
        assert!(validate(&[Operation::RequireRange { min: 2.0, max: 1.0 }]).is_err());
    }

    #[test]
    fn applies_legacy_offset_only_above_the_threshold() {
        let operations = [Operation::OffsetAbove { threshold: 8192.0, offset: -65535.0 }];
        validate(&operations).unwrap();
        assert_eq!(decode(&operations, 8192), Some(8192.0));
        assert_eq!(decode(&operations, 8193), Some(-57342.0));
        assert_eq!(decode(&operations, 65534), Some(-1.0));
        assert!(validate(&[Operation::OffsetAbove { threshold: f64::NAN, offset: 0.0 }]).is_err());
    }

    #[test]
    fn explicit_encode_preserves_bits_and_rejects_overflow() {
        let ops = [
            EncodeOperation::InverseScale {
                multiply: 1.0,
                divide: 10.0,
                offset: 2.0,
            },
            EncodeOperation::Round {
                mode: Rounding::Nearest,
            },
            EncodeOperation::SignedBits { width: 8 },
            EncodeOperation::MergeBits {
                base: 0xa000,
                offset: 4,
                width: 8,
            },
        ];
        validate_encode(&ops).unwrap();
        assert_eq!(encode(&ops, 1.0).unwrap(), 0xaf60);
        assert!(encode(&ops, 50.0).is_err());
        assert!(
            encode(
                &[EncodeOperation::IfEqual {
                    value: 0.0,
                    then: None
                }],
                0.0
            )
            .is_err()
        );
        assert!(
            encode(
                &[EncodeOperation::Round {
                    mode: Rounding::Truncate
                }],
                f64::NAN
            )
            .is_err()
        );
    }

    #[test]
    fn extracts_signed_fields_and_handles_sentinel_values() {
        let operations = [
            Operation::Bits {
                offset: 4,
                width: 8,
            },
            Operation::IfEqual {
                value: 127.0,
                then: None,
            },
            Operation::Signed { width: 8 },
            Operation::Scale {
                multiply: 1.0,
                divide: 10.0,
                offset: 2.0,
            },
        ];
        validate(&operations).unwrap();
        assert_eq!(decode(&operations, 0xf6a), Some(1.0));
        assert_eq!(decode(&operations, 0x7f0), None);
        assert!(
            validate(&[Operation::Bits {
                offset: 47,
                width: 2
            }])
            .is_err()
        );
        assert!(
            validate(&[Operation::Scale {
                multiply: 1.0,
                divide: 0.0,
                offset: 0.0
            }])
            .is_err()
        );
    }
}
