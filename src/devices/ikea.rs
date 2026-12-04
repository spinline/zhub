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
#[derive(Clone, Copy, Debug)]
pub(crate) struct Transition {
    duration: Option<std::time::Duration>,
    self_clears: bool,
}

impl Transition {
    pub fn new(key: &str, value: Option<&serde_json::Value>, tenths: f64) -> Self {
        let stopping = value.is_some_and(|value| {
            value
                .as_str()
                .is_some_and(|text| matches!(text, "stop" | "0"))
                || value.as_f64() == Some(0.0)
        });
        let color = key
            .split('_')
            .any(|word| matches!(word, "color" | "colortemp" | "hue" | "saturation"));
        Self {
            duration: (color && tenths > 0.0 && !stopping)
                .then(|| std::time::Duration::from_secs_f64(tenths.min(65535.0) / 10.0)),
            self_clears: matches!(key, "brightness_move" | "brightness_step"),
        }
    }

    pub fn needs_stop(
        self,
        frozen_until: Option<std::time::Instant>,
        now: std::time::Instant,
    ) -> bool {
        !self.self_clears && frozen_until.is_some_and(|until| now <= until)
    }

    pub fn after_success(self, now: std::time::Instant) -> Option<std::time::Instant> {
        self.duration.and_then(|duration| now.checked_add(duration))
    }
}

pub(crate) fn color_temperature_payload(mired: f64, transition: u16) -> anyhow::Result<Vec<u8>> {
    use anyhow::Context;
    anyhow::ensure!(transition != u16::MAX, "color transition outside its range");
    let (x, y) = crate::light_color::temperature_xy(mired)
        .context("temperature outside the XY conversion table")?;
    let mut payload = Vec::with_capacity(8);
    for value in [
        (x * 65535.0).round() as u16,
        (y * 65535.0).round() as u16,
        transition,
    ] {
        payload.extend(value.to_le_bytes());
    }
    payload.extend([0, 0]);
    Ok(payload)
}

pub(crate) fn convert_temperature_command(payload: &[u8]) -> anyhow::Result<Vec<u8>> {
    let [a, b, c, d, ..] = payload else {
        anyhow::bail!("invalid color temperature command");
    };
    let mut xy = color_temperature_payload(
        f64::from(u16::from_le_bytes([*a,*b])),
        u16::from_le_bytes([*c,*d]),
    )?;
    if let Some(options) = payload.get(4..6) {
        xy[6..8].copy_from_slice(options);
    }
    Ok(xy)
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
    fn only_successful_steps_change_freeze_state() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let color = Transition::new("color_temp", None, 50.0);
        let brightness = Transition::new("brightness", None, 0.0);
        let move_level = Transition::new("brightness_move", None, 0.0);
        let mut memory = None;
        assert!(!brightness.needs_stop(memory, now)); // color command failed
        memory = color.after_success(now);
        assert!(brightness.needs_stop(memory, now)); // failed Stop leaves the deadline intact
        assert!(!move_level.needs_stop(memory, now));
        assert!(!brightness.needs_stop(memory, now + Duration::from_secs(6)));
        assert!(brightness.after_success(now).is_none());
    }

    #[test]
    fn xy_temperature_rejects_the_reserved_transition() {
        let payload = color_temperature_payload(300.0, u16::MAX - 1).unwrap();
        assert_eq!(payload[4..6], [0xfe, 0xff]);
        assert!(color_temperature_payload(300.0, u16::MAX).is_err());
        assert!(convert_temperature_command(&[0x2c, 1, 0xff, 0xff, 0, 0]).is_err());
    }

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
