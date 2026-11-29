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

/// The IKEA wrapper records freezing while color transitions run. A Level
/// Control stop clears it before the next command, unless that command clears it itself.
pub(crate) fn track_transition(
    frozen_until: &mut Option<std::time::Instant>,
    key: &str,
    value: Option<&serde_json::Value>,
    tenths: f64,
    now: std::time::Instant,
) -> bool {
    let needs_stop = frozen_until.is_some_and(|until| now <= until)
        && !matches!(key, "brightness_move" | "brightness_step");
    let stopping = value.is_some_and(|value| {
        value
            .as_str()
            .is_some_and(|text| matches!(text, "stop" | "0"))
            || value.as_f64() == Some(0.0)
    });
    let color = key
        .split('_')
        .any(|word| matches!(word, "color" | "colortemp" | "hue" | "saturation"));
    *frozen_until = if color && tenths > 0.0 && !stopping {
        Some(now + std::time::Duration::from_secs_f64(tenths.min(65535.0) / 10.0))
    } else {
        None
    };
    needs_stop
}

pub(crate) fn restore_settings(
    device: &crate::store::Device,
) -> Vec<(&'static str, serde_json::Value)> {
    use serde_json::{Value, json};
    let mut settings = Vec::new();
    if device
        .state
        .get("color_options")
        .and_then(Value::as_u64)
        .is_some_and(|flags| flags & 1 == 1)
    {
        settings.push(("color_options", json!(1)));
    }
    if device.state.get("execute_if_off").and_then(Value::as_bool) == Some(true) {
        settings.push(("execute_if_off", json!(true)));
    }
    if let Some(level) = device.state.get("on_level") {
        settings.push(("on_level", level.clone()));
    }
    settings
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn restores_only_the_settings_that_ikea_loses_on_power_cycle() {
        use serde_json::json;
        let mut device = crate::store::Device::new("00:00:00:00:00:00:00:01".into(), 1);
        device
            .state
            .insert("current_level_startup".into(), json!(80));
        device.state.insert("color_options".into(), json!(0));
        device.state.insert("execute_if_off".into(), json!(false));
        assert!(restore_settings(&device).is_empty());
        device.state.insert("execute_if_off".into(), json!(true));
        device.state.insert("color_options".into(), json!(1));
        device.state.insert("on_level".into(), json!("previous"));
        assert_eq!(
            restore_settings(&device),
            [
                ("color_options", json!(1)),
                ("execute_if_off", json!(true)),
                ("on_level", json!("previous")),
            ]
        );
    }

    #[test]
    fn handles_threshold_and_legacy_non_semantic_firmware() {
        assert!(!suppress_off_transition(None));
        assert!(!suppress_off_transition(Some("1.0.012")));
        assert!(suppress_off_transition(Some("1.0.013")));
        assert!(!suppress_off_transition(Some("1.1.1.0-5.7.2.0")));
        assert!(suppress_off_transition(Some("2.1.214")));
    }
}
