//! Bounded, read-only numeric conversions for catalog attributes and datapoints.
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
        };
        if !value.is_finite() {
            return None;
        }
    }
    Some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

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
