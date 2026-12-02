//! Standard ZCL chromaticity and hue/saturation commands.
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use serde_json::{Map, Value as Json, json};

use crate::{
    devices::{Feature, Source},
    z2m_light::{Part, Step, Target},
    zcl::cluster,
};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Capabilities {
    #[serde(default)]
    pub xy: bool,
    #[serde(default)]
    pub hs: bool,
    #[serde(default)]
    pub enhanced_hue: bool,
    #[serde(default)]
    pub apply_red_fix: bool,
    #[serde(skip)]
    pub effects: bool,
}

impl Capabilities {
    pub fn from_features(features: &[Feature]) -> Self {
        let find = |key| features.iter().find(|f| f.key == key);
        Self {
            xy: find("color_x").is_some(),
            hs: find("color_hue").is_some(),
            enhanced_hue: find("color_hue")
                .is_some_and(|f| matches!(f.source, Source::Attr { attr: 0x4000, .. })),
            apply_red_fix: find("color_red_fix").is_some(),
            effects: find("effect").is_some_and(|f| {
                matches!(
                    f.source,
                    Source::Command(crate::devices::Command::StandardColorEffect)
                )
            }),
        }
    }

    pub fn enabled(self) -> bool {
        self.xy || self.hs
    }
}

fn request_number(value: &Json, max: f64) -> Result<f64> {
    let value = value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .context("color component must be numeric")?;
    ensure!(
        (0.0..=max).contains(&value),
        "color component outside its range"
    );
    Ok(value)
}

fn rounded(value: f64, digits: f64) -> f64 {
    (value * digits + 0.5).floor() / digits
}

pub(crate) fn rgb_to_xy([r, g, b]: [f64; 3], gamma: bool) -> (f64, f64) {
    let adjust = |v: f64| {
        if !gamma {
            return v;
        }
        if v > 0.04045 {
            ((v + 0.055) / 1.055).powf(2.4)
        } else {
            v / 12.92
        }
    };
    let (r, g, b) = (adjust(r), adjust(g), adjust(b));
    let x = r * 0.664511 + g * 0.154324 + b * 0.162028;
    let y = r * 0.283881 + g * 0.668433 + b * 0.047685;
    let sum = x + y + r * 0.000088 + g * 0.07231 + b * 0.986039;
    if sum == 0.0 {
        (0.0, 0.0)
    } else {
        (x / sum, y / sum)
    }
}

fn rounded_xy((x, y): (f64, f64)) -> (f64, f64) {
    (rounded(x, 10000.0), rounded(y, 10000.0))
}

fn hsv_rgb(h: f64, s: f64, v: f64) -> [f64; 3] {
    let h = (h / 60.0).rem_euclid(6.0);
    let s = s / 100.0;
    let v = v / 100.0;
    let f = h.fract();
    let p = v * (1.0 - s);
    let q = v * (1.0 - f * s);
    let t = v * (1.0 - (1.0 - f) * s);
    match h as u8 {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}

enum Input {
    Xy(f64, f64),
    Rgb([f64; 3]),
    Hs {
        hue: Option<f64>,
        sat: Option<f64>,
        value: Option<f64>,
        direction: u8,
    },
}

pub(crate) fn hex_rgb(hex: &str) -> Result<[f64; 3]> {
    let octets = hex.strip_prefix('#').unwrap_or(hex).as_bytes();
    ensure!(
        octets.len() == 6 && octets.iter().all(u8::is_ascii_hexdigit),
        "expected a six-digit RGB color"
    );
    let n = u32::from_str_radix(std::str::from_utf8(octets)?, 16)?;
    Ok([n >> 16, (n >> 8) & 255, n & 255].map(|v| f64::from(v) / 255.0))
}

fn triple(input: &Json) -> Result<[Json; 3]> {
    let values: Vec<_> = input
        .as_str()
        .context("expected a comma-separated color")?
        .split(',')
        .take(4)
        .map(|item| item.trim().parse::<f64>().map(|number| json!(number)))
        .collect::<std::result::Result<_, _>>()?;
    values
        .try_into()
        .map_err(|_| anyhow::anyhow!("expected three color components"))
}

fn parse(input: &Json) -> Result<Input> {
    if let Some(hex) = input.as_str() {
        return Ok(Input::Rgb(hex_rgb(hex)?));
    }
    let o = input
        .as_object()
        .context("expected a color object or hex string")?;
    if let (Some(x), Some(y)) = (o.get("x"), o.get("y")) {
        return Ok(Input::Xy(request_number(x, 1.0)?, request_number(y, 1.0)?));
    }
    if let (Some(r), Some(g), Some(b)) = (o.get("r"), o.get("g"), o.get("b")) {
        return Ok(Input::Rgb(
            [
                request_number(r, 255.0)?,
                request_number(g, 255.0)?,
                request_number(b, 255.0)?,
            ]
            .map(|v| v / 255.0),
        ));
    }
    if let Some(rgb) = o.get("rgb") {
        let [r, g, b] = triple(rgb)?;
        return Ok(Input::Rgb(
            [
                request_number(&r, 255.0)?,
                request_number(&g, 255.0)?,
                request_number(&b, 255.0)?,
            ]
            .map(|v| v / 255.0),
        ));
    }
    if let Some(hex) = o.get("hex") {
        return Ok(Input::Rgb(hex_rgb(
            hex.as_str().context("expected RGB hex")?,
        )?));
    }
    let mut owned = None;
    let mut hue = o.get("h").or_else(|| o.get("hue"));
    let mut sat = o.get("s").or_else(|| o.get("saturation"));
    let mut value = o.get("v").or_else(|| o.get("b")).or_else(|| o.get("value"));
    let mut lightness = o.get("l");
    for key in ["hsl", "hsb", "hsv"] {
        if let Some(input) = o.get(key) {
            let [h, s, v] = owned.insert(triple(input)?);
            hue = Some(h);
            sat = Some(s);
            if key == "hsl" {
                lightness = Some(v);
            } else {
                value = Some(v);
            }
            break;
        }
    }
    let hue = hue
        .map(|n| request_number(n, 360.0).map(|h| h % 360.0))
        .transpose()?;
    let mut sat = sat.map(|n| request_number(n, 100.0)).transpose()?;
    let mut value = value.map(|n| request_number(n, 100.0)).transpose()?;
    if let Some(lightness) = lightness {
        let l = request_number(lightness, 100.0)? / 100.0;
        let s = sat.context("HSL requires saturation")? / 100.0;
        let v = l + s * l.min(1.0 - l);
        sat = Some(if v == 0.0 { 0.0 } else { 200.0 * (1.0 - l / v) });
        value = Some(100.0 * v);
    }
    ensure!(
        hue.is_some() || sat.is_some(),
        "expected XY, RGB or hue/saturation"
    );
    let direction = o
        .get("direction")
        .map(|v| request_number(v, 3.0))
        .transpose()?
        .unwrap_or(0.0) as u8;
    Ok(Input::Hs {
        hue,
        sat,
        value,
        direction,
    })
}

pub(crate) fn philips_xy(value: &Json) -> Result<(f64, f64)> {
    match parse(value)? {
        Input::Xy(x, y) => Ok((x, y)),
        Input::Rgb(rgb) => Ok(rounded_xy(rgb_to_xy(rgb, true))),
        Input::Hs { hue: Some(h), sat: Some(s), value, .. } =>
            Ok(rounded_xy(rgb_to_xy(hsv_rgb(h, s, value.unwrap_or(100.0)), true))),
        _ => bail!("Philips2 requires both hue and saturation"),
    }
}

pub(crate) fn move_to_color_temperature_payload(mired: u16, transition: u16, options: [u8; 2]) -> Vec<u8> {
    let [temp_low, temp_high] = mired.to_le_bytes();
    let [time_low, time_high] = transition.to_le_bytes();
    vec![temp_low, temp_high, time_low, time_high, options[0], options[1]]
}

pub fn plan(message: &Map<String, Json>, target: &Target, tenths: f64) -> Result<Part> {
    let capabilities = target.color;
    ensure!(capabilities.enabled(), "device has no color controls");
    ensure!(
        (0.0..=65534.0).contains(&tenths),
        "color transition outside its range"
    );
    let time = (tenths as u16).to_le_bytes();
    let specific = |cluster, command, payload| Step::Command {
        cluster,
        command,
        payload,
    };
    let color = |command, mut data: Vec<u8>| {
        data.extend(time);
        data.extend([0, 0]); // ZCL Color Control options mask and override
        specific(cluster::COLOR, command, data)
    };
    let mut steps = Vec::new();
    let mut state = Map::new();
    let input = parse(&message["color"])?;
    let mode = match input {
        Input::Hs {
            hue,
            sat,
            value,
            direction,
        } if capabilities.hs => {
            if let Some(v) = value {
                ensure!(target.has_level, "device does not support brightness");
                steps.push(specific(
                    cluster::LEVEL,
                    4,
                    vec![(v * 254.0 / 100.0).round() as u8, time[0], time[1], 0, 0],
                ));
            }
            if let Some(h) = hue {
                state.insert("hue".into(), json!(h));
                let mut payload = if capabilities.enhanced_hue {
                    ((h * 65535.0 / 360.0).round() as u16)
                        .to_le_bytes()
                        .to_vec()
                } else {
                    vec![(h * 254.0 / 360.0).round() as u8]
                };
                let command = match sat {
                    Some(s) => {
                        state.insert("saturation".into(), json!(s));
                        payload.push((s * 254.0 / 100.0).round() as u8);
                        if capabilities.enhanced_hue {
                            0x43
                        } else {
                            0x06
                        }
                    }
                    None => {
                        payload.push(direction);
                        if capabilities.enhanced_hue { 0x40 } else { 0 }
                    }
                };
                steps.push(color(command, payload));
            } else if let Some(s) = sat {
                state.insert("saturation".into(), json!(s));
                steps.push(color(0x03, vec![(s * 254.0 / 100.0).round() as u8]));
            }
            "hs"
        }
        input => {
            ensure!(capabilities.xy, "device does not support XY commands");
            let (mut x, mut y) = match input {
                Input::Xy(x, y) => (x, y),
                Input::Rgb(rgb) => rounded_xy(rgb_to_xy(rgb, true)),
                Input::Hs {
                    hue: Some(h),
                    sat: Some(s),
                    value,
                    ..
                } => rounded_xy(rgb_to_xy(hsv_rgb(h, s, value.unwrap_or(100.0)), false)),
                _ => bail!("XY conversion needs both hue and saturation"),
            };
            if capabilities.apply_red_fix && x == 0.701 && y == 0.299 {
                (x, y) = (0.7006, 0.2993);
            }
            let mut payload = ((x * 65535.0).round() as u16).to_le_bytes().to_vec();
            payload.extend(((y * 65535.0).round() as u16).to_le_bytes());
            steps.push(color(0x07, payload));
            state.extend([("x".into(), json!(x)), ("y".into(), json!(y))]);
            "xy"
        }
    };
    Ok(Part {
        steps,
        state: vec![("color_mode", json!(mode)), ("color", Json::Object(state))],
    })
}

pub fn component(attribute: u16, raw: i64) -> Option<(&'static str, Json)> {
    let n = raw as f64;
    Some(match attribute {
        3 | 4 => (
            if attribute == 3 { "x" } else { "y" },
            json!(rounded(n / 65535.0, 10000.0)),
        ),
        0 => ("hue", json!(rounded(n * 360.0 / 254.0, 1.0))),
        1 => ("saturation", json!(rounded(n * 100.0 / 254.0, 1.0))),
        0x4000 => ("hue", json!(rounded(n * 360.0 / 65535.0, 10.0))),
        _ => return None,
    })
}

pub fn is_color_internal(key: &str) -> bool {
    matches!(
        key,
        "color_mode" | "color_x" | "color_y" | "color_hue" | "color_saturation" | "color_red_fix"
    )
}

/// ZCL defines zero as undefined, and 0xff00 through 0xffff are reserved.
pub(crate) fn valid_reported_color_temp(raw: i64) -> bool {
    (1..=0xfeff).contains(&raw)
}

pub fn apply_reports(
    device: &mut crate::store::Device,
    features: &[Feature],
    records: &[crate::zcl::AttributeRecord],
) {
    let capabilities = Capabilities::from_features(features);
    if !capabilities.enabled() {
        return;
    }
    let mut state = Map::new();
    let mut incoming_mode = None;
    for record in records {
        let Some(raw) = record.value.as_ref().and_then(|value| value.as_i64()) else {
            continue;
        };
        match record.id {
            8 => {
                incoming_mode = Some(match raw {
                    0 => json!("hs"),
                    1 => json!("xy"),
                    2 => json!("color_temp"),
                    _ => json!(raw),
                })
            }
            3 | 4 if capabilities.xy => {
                if let Some((key, value)) = component(record.id, raw) {
                    state.insert(key.into(), value);
                }
            }
            0 | 1 | 0x4000
                if capabilities.hs
                    && (record.id != 0
                        || !capabilities.enhanced_hue
                        || !records
                            .iter()
                            .any(|item| item.id == 0x4000 && item.value.is_some())) =>
            {
                if let Some((key, value)) = component(record.id, raw) {
                    state.insert(key.into(), value);
                }
            }
            _ => {}
        }
    }
    let color_temp = records
        .iter()
        .find(|item| item.id == 7)
        .and_then(|item| item.value.as_ref()?.as_i64())
        .filter(|&raw| valid_reported_color_temp(raw))
        .map(|n| json!(n));
    if incoming_mode.is_some() || color_temp.is_some() || !state.is_empty() {
        update(device, incoming_mode, color_temp, state);
    }
}

pub fn merge(state: &mut std::collections::BTreeMap<String, Json>, key: &str, value: Json) {
    if key == "color"
        && let Json::Object(fields) = &value
        && let Some(Json::Object(existing)) = state.get_mut(key)
    {
        existing.extend(fields.clone());
        return;
    }
    state.insert(key.to_owned(), value);
}

pub(crate) fn effect_or_motion(
    key: &str,
    value: &Json,
    message: &Map<String, Json>,
    tenths: f64,
) -> Result<Part> {
    let mut steps = Vec::new();
    let (key, operation) = if key == "effect" {
        let effect = value
            .as_str()
            .context("light effect must be text")?
            .to_ascii_lowercase();
        match effect.as_str() {
            "colorloop" => {
                let period = message
                    .get("transition")
                    .map(|v| v.as_f64().context("invalid colorloop period"))
                    .transpose()?
                    .unwrap_or(15.0);
                (
                    "hue_move",
                    json!((255.0 / period).round().clamp(1.0, 255.0)),
                )
            }
            "stop_colorloop" => ("hue_move", json!("stop")),
            name => {
                use crate::devices::Command;
                for frame in Command::StandardEffect.frames(&json!(name))? {
                    steps.push(Step::Command {
                        cluster: frame.cluster,
                        command: frame.command,
                        payload: frame.payload,
                    });
                }
                return Ok(Part {
                    steps,
                    state: Vec::new(),
                });
            }
        }
    } else {
        (key, value.clone())
    };
    let hue = key.starts_with("hue_");
    let step = key.ends_with("_step");
    let stop = !step && operation.as_str() == Some("stop");
    let number = if stop {
        0.0
    } else if let Some(text) = operation.as_str() {
        text.parse::<f64>()?
    } else {
        operation.as_f64().context("invalid color motion rate")?
    };
    ensure!(
        (-255.0..=255.0).contains(&number),
        "color motion rate outside range"
    );
    let (command, mut payload, read_after) = if step {
        ensure!(
            (0.0..=255.0).contains(&tenths),
            "color step transition outside range"
        );
        let payload = vec![
            if number > 0.0 { 1 } else { 3 },
            number.abs() as u8,
            tenths as u8,
        ];
        (
            if hue { 2 } else { 5 },
            payload,
            Some(100 + (tenths * 100.0) as u64),
        )
    } else {
        let (mode, rate) = if number == 0.0 {
            (0, 1)
        } else {
            (if number > 0.0 { 1 } else { 3 }, number.abs() as u8)
        };
        (
            if hue { 1 } else { 4 },
            vec![mode, rate],
            (number == 0.0).then_some(100),
        )
    };
    payload.extend([0, 0]);
    steps.push(Step::Command {
        cluster: cluster::COLOR,
        command,
        payload,
    });
    if let Some(after_ms) = read_after {
        steps.push(Step::Read {
            cluster: cluster::COLOR,
            attributes: vec![if hue { 0 } else { 1 }, 8],
            after_ms,
        });
    }
    Ok(Part {
        steps,
        state: Vec::new(),
    })
}

// Upstream's D65 lookup is indexed in 10 K increments. Keeping it in the
// binary's read-only segment avoids allocating or populating a runtime table.
pub(crate) fn temperature_xy(mired: f64) -> Option<(f64, f64)> {
    let kelvin = (1_000_000.0 / mired).round();
    if !(1000.0..20010.0).contains(&kelvin) {
        return None;
    }
    let index = ((kelvin as usize - 1000) / 10) * 16;
    let bytes = include_bytes!("light_color_xy.bin");
    Some((
        f64::from_le_bytes(bytes[index..index + 8].try_into().ok()?),
        f64::from_le_bytes(bytes[index + 8..index + 16].try_into().ok()?),
    ))
}

fn xy_hs(x: f64, y: f64) -> (f64, f64) {
    if y == 0.0 {
        return (0.0, 0.0);
    }
    let (x, z) = (x / y, (1.0 - x - y) / y);
    let (r, g, b) = (
        x * 1.656492 - 0.354851 - z * 0.255038,
        -x * 0.707196 + 1.655397 + z * 0.036152,
        x * 0.051713 - 0.121364 + z * 1.01153,
    );
    let (r, g, b) = (r.max(0.0), g.max(0.0), b.max(0.0));
    let max = r.max(g).max(b);
    let d = max - r.min(g).min(b);
    if d == 0.0 {
        return (0.0, 0.0);
    }
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    };
    (
        rounded(h * 60.0, 1.0),
        rounded(100.0 * d / max, 1.0),
    )
}

pub fn update(
    device: &mut crate::store::Device,
    mode: Option<Json>,
    temp: Option<Json>,
    incoming: Map<String, Json>,
) {
    if device.options.get("color_sync").and_then(Json::as_bool) == Some(false) {
        if let Some(mode) = mode {
            device.state.insert("color_mode".into(), mode);
        }
        if let Some(temp) = temp {
            device.state.insert("color_temp".into(), temp);
        }
        if !incoming.is_empty() {
            merge(&mut device.state, "color", Json::Object(incoming));
        }
        return;
    }
    let mode = mode
        .or_else(|| device.state.get("color_mode").cloned())
        .or_else(|| {
            let has_xy = incoming.contains_key("x") || incoming.contains_key("y");
            if incoming.contains_key("hue") || (!has_xy && incoming.contains_key("saturation")) {
                Some(json!("hs"))
            } else if has_xy {
                Some(json!("xy"))
            } else if temp.is_some() {
                Some(json!("color_temp"))
            } else {
                None
            }
        });
    let old = device.state.get("color").and_then(Json::as_object);
    let temperature = temp
        .as_ref()
        .or_else(|| device.state.get("color_temp"))
        .and_then(Json::as_f64);
    let get = |key| {
        incoming
            .get(key)
            .or_else(|| old?.get(key))
            .and_then(Json::as_f64)
    };
    let pair = |x, y| {
        [old, Some(&incoming)]
            .into_iter()
            .flatten()
            .any(|o| o.contains_key(x) && o.contains_key(y))
    };
    let wants_xy = pair("x", "y");
    let wants_hs = pair("hue", "saturation");
    let mut next = Map::new();
    let mut xy = None;
    let mut derived_temp = None;
    match mode.as_ref().and_then(Json::as_str) {
        Some("hs") => {
            let (h, s) = (get("hue"), get("saturation"));
            if let Some(h) = h {
                next.insert("hue".into(), json!(h));
            }
            if let Some(s) = s {
                next.insert("saturation".into(), json!(s));
            }
            if let (Some(h), Some(s)) = (h, s) {
                xy = Some(rgb_to_xy(hsv_rgb(h, s, 100.0), false));
            }
        }
        Some("xy") => {
            let (x, y) = (get("x"), get("y"));
            if let Some(x) = x {
                next.insert("x".into(), json!(x));
            }
            if let Some(y) = y {
                next.insert("y".into(), json!(y));
            }
            if let (Some(x), Some(y)) = (x, y) {
                xy = Some((x, y));
            }
        }
        Some("color_temp") => {
            xy = temperature.and_then(temperature_xy);
        }
        _ => {}
    }
    let mode_name = mode.as_ref().and_then(Json::as_str);
    if let Some((x, y)) = xy {
        if wants_xy && mode_name != Some("xy") {
            next.extend([
                ("x".into(), json!(rounded(x, 10000.0))),
                ("y".into(), json!(rounded(y, 10000.0))),
            ]);
        }
        if wants_hs && mode_name != Some("hs") {
            let (h, s) = xy_hs(x, y);
            next.extend([("hue".into(), json!(h)), ("saturation".into(), json!(s))]);
        }
        if temperature.is_some() && matches!(mode_name, Some("xy" | "hs")) {
            let n = (x - 0.332) / (0.1858 - y);
            let kelvin = (437.0 * n.powi(3) + 3601.0 * n.powi(2) + 6861.0 * n + 5517.0).abs();
            let low = device
                .state
                .get("color_temp_min")
                .and_then(Json::as_f64)
                .unwrap_or(1.0);
            let high = device
                .state
                .get("color_temp_max")
                .and_then(Json::as_f64)
                .unwrap_or(65535.0);
            if low <= high && kelvin.is_finite() && kelvin > 0.0 {
                derived_temp = Some(json!((1_000_000.0 / kelvin).round().clamp(low, high)));
            }
        }
    }
    if let Some(mode) = mode {
        device.state.insert("color_mode".into(), mode);
    }
    if let Some(temp) = derived_temp.or(temp) {
        device.state.insert("color_temp".into(), temp);
    }
    // Preserve freshly reported components as the companion coordinate may
    // arrive in a different frame. Synchronized values take precedence.
    let mut values = incoming;
    values.extend(next);
    if !values.is_empty() {
        merge(&mut device.state, "color", Json::Object(values));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::common;
    use crate::store::Device;

    #[test]
    fn startup_and_live_temperature_share_safe_physical_limits() {
        let mut lamp = Device::new("00:00:00:00:00:00:00:01".into(), 1);
        let startup = common::color_temp_startup(153.0, 500.0, &[]);
        for feature in [&common::COLOR_TEMP, &startup] {
            assert_eq!(feature.range(&lamp), (Some(153.0), Some(500.0)));
        }
        lamp.state.extend([("color_temp_min".into(),json!(188)),("color_temp_max".into(),json!(452))]);
        for feature in [&common::COLOR_TEMP, &startup] {
            assert_eq!(feature.range(&lamp), (Some(188.0), Some(452.0)));
        }
        lamp.state.insert("color_temp_max".into(), json!(0xffff));
        assert_eq!(startup.range(&lamp), (Some(188.0), Some(500.0)));
        lamp.state.insert("color_temp_max".into(), json!(170));
        assert_eq!(startup.range(&lamp), (Some(153.0), Some(500.0)));
    }

    #[test]
    fn partial_saturation_retains_its_color_space_and_later_hue() {
        let mut lamp = Device::new("00:00:00:00:00:00:00:01".into(), 1);
        update(&mut lamp, None, None, Map::from_iter([("saturation".into(),json!(87))]));
        assert_eq!(lamp.state["color_mode"], "hs");
        assert_eq!(lamp.state["color"], json!({"saturation":87.0}));
        update(&mut lamp, None, None, Map::from_iter([("hue".into(),json!(260))]));
        assert_eq!(lamp.state["color"], json!({"hue":260.0,"saturation":87.0}));
    }
}
