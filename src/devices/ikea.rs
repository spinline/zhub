//! Firmware-specific IKEA light behavior.
pub(crate) fn suppress_off_transition(firmware: Option<&str>) -> bool {
    let Some(firmware) = firmware else {
        return false;
    };
    let firmware = firmware.trim().trim_start_matches(['v', '=']);
    let (core, suffix) = firmware
        .split_once(['-', '+'])
        .map_or((firmware, None), |(version, suffix)| {
            (version, Some(suffix))
        });
    if suffix.is_some_and(|suffix| {
        suffix.is_empty()
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b".-+".contains(&b))
    }) {
        return false;
    }
    let mut parts = core.split('.');
    let mut number = || {
        parts
            .next()
            .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))?
            .parse::<u32>()
            .ok()
    };
    let version = [number(), number(), number()];
    match version {
        [Some(major), Some(minor), Some(patch)] if parts.next().is_none() => {
            [major, minor, patch] > [1, 0, 12]
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn handles_threshold_and_legacy_non_semantic_firmware() {
        assert!(!suppress_off_transition(None));
        assert!(!suppress_off_transition(Some("1.0.012")));
        assert!(suppress_off_transition(Some("1.0.013")));
        assert!(!suppress_off_transition(Some("1.1.1.0-5.7.2.0")));
        assert!(suppress_off_transition(Some("2.1.214")));
    }
}
