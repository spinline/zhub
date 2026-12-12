//! Philips Hue devices (zigbee-herdsman-converters `src/devices/philips.ts`,
//! `src/lib/philips.ts`).

use super::EnumLabels;

use anyhow::{Result, bail};

use super::common::{self, level_config};
use super::{Action, Command, CommandFrame, Conv, Feature, Kind, Place, Preset, Source, Write};
use crate::zcl::{cluster, types};

/// Signify's manufacturer-specific cluster carrying Hue effects
pub(crate) const HUE_EFFECT_CLUSTER: u16 = 0xFC03;
/// Signify's cluster the Hue switches send their button notifications on

pub(crate) const SIGNIFY: u16 = 0x100B;

/// ZCL Trigger Effect identifiers
const ZCL_EFFECTS: &[(&str, u8)] = &[
    ("blink", 0x00),
    ("breathe", 0x01),
    ("okay", 0x02),
    ("channel_change", 0x0B),
    ("finish_effect", 0xFE),
    ("stop_effect", 0xFF),
];

/// Hue effect types (`hueEffects` in Zigbee2MQTT); those of white ambiance lights
const HUE_EFFECTS: &[(&str, u8)] = &[
    ("candle", 0x01),
    ("fireplace", 0x02),
    ("colorloop", 0x03),
    ("sunrise", 0x09),
    ("sparkle", 0x0A),
    ("opal", 0x0B),
    ("glisten", 0x0C),
    ("sunset", 0x0D),
    ("underwater", 0x0E),
    ("cosmos", 0x0F),
    ("sunbeam", 0x10),
    ("enchant", 0x11),
];

/// The effect list Zigbee2MQTT exposes for a Hue light without color
const EFFECTS: &[&str] = &[
    "blink",
    "breathe",
    "okay",
    "channel_change",
    "candle",
    "sunset",
    "sunrise",
    "sparkle",
    "opal",
    "glisten",
    "underwater",
    "cosmos",
    "sunbeam",
    "enchant",
    "none",
    "finish_effect",
    "stop_effect",
    "stop_hue_effect",
];

/// Signify's multi-color command: flags (LE), then the fields the flags announce.
/// 0x01 on/off, 0x20 effect type.
fn hue_frame(payload: Vec<u8>) -> CommandFrame {
    CommandFrame {
        cluster: HUE_EFFECT_CLUSTER,
        manufacturer: Some(SIGNIFY),
        command: 0x00,
        payload,
    }
}

/// As Zigbee2MQTT's `philipsTz.effect`: the stop variants all end Hue effects, and the
/// ZCL ones also stop the ZCL effect
pub fn effect_frames(name: &str) -> Result<Vec<CommandFrame>> {
    effect_frames_for_color(name, false)
}

pub(super) fn effect_frames_for_color(name: &str, color: bool) -> Result<Vec<CommandFrame>> {
    if !color && matches!(name, "fireplace" | "colorloop") {
        bail!("this effect requires a color light");
    }
    let stop_hue = || hue_frame(vec![0x20, 0x00, 0x00]);
    let zcl = |name: &str| {
        ZCL_EFFECTS
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, id)| common::trigger_effect_frame(*id))
    };
    Ok(match name {
        "none" | "stop_hue_effect" => vec![stop_hue()],
        "finish_effect" | "stop_effect" => {
            vec![stop_hue(), zcl(name).expect("stop effects are ZCL effects")]
        }
        _ => {
            if let Some(&(_, effect)) = HUE_EFFECTS.iter().find(|(n, _)| *n == name) {
                vec![hue_frame(vec![0x21, 0x00, 0x01, effect])]
            } else if let Some(frame) = zcl(name) {
                vec![frame]
            } else {
                bail!("unknown effect: {name}");
            }
        }
    })
}

/// Use the same Hue effect command path for future catalog profiles and the
/// existing native definitions. Legacy lights retain their selected effects.
pub(super) fn effect_feature(color: bool) -> Feature {
    let mut feature = EFFECT.clone();
    if color {
        feature.source = Source::Command(Command::HueColorEffect);
        feature.kind = Kind::Enum {
            values: EnumLabels::Static(&[
                "blink",
                "breathe",
                "okay",
                "channel_change",
                "candle",
                "fireplace",
                "colorloop",
                "sunset",
                "sunrise",
                "sparkle",
                "opal",
                "glisten",
                "underwater",
                "cosmos",
                "sunbeam",
                "enchant",
                "none",
                "finish_effect",
                "stop_effect",
                "stop_hue_effect",
            ]),
        };
    }
    feature
}

pub(crate) const ATOMIC_KEYS: &[&str] = &[
    "state",
    "brightness",
    "brightness_percent",
    "color",
    "color_temp",
    "color_temp_percent",
    "transition",
    "effect_color",
    "effect_speed",
    "gradient_offset",
    "gradient_scale",
];

pub(crate) const POWER_ON_KEYS: &[&str] = &[
    "hue_power_on_behavior",
    "hue_power_on_brightness",
    "hue_power_on_color_temperature",
    "hue_power_on_color",
];
pub(crate) const PHILIPS2_KEYS: &[&str] = &[
    "effect_speed",
    "effect_color",
    "gradient_scale",
    "gradient_offset",
];

pub(crate) struct PowerOn {
    pub writes: Vec<CommandFrame>,
    pub state: serde_json::Value,
}

pub(crate) fn power_on(
    message: &serde_json::Map<String, serde_json::Value>,
    supports_color: bool,
    capabilities: u16,
) -> Result<PowerOn> {
    use serde_json::{Value, json};
    let mode = match message.get("hue_power_on_behavior").and_then(Value::as_str) {
        Some("default" | "on") => "on",
        Some("off") => "off",
        Some("recover") => "recover",
        _ => bail!("hue_power_on_behavior must be default, on, off or recover"),
    };
    let mut state = json!(mode);
    let mut writes = Vec::with_capacity(5);
    let mut write = |cluster, attr, ty, value: u16, manufacturer| {
        let bytes = value.to_le_bytes();
        writes.push(CommandFrame {
            cluster,
            manufacturer,
            command: crate::zcl::cmd::WRITE_ATTRIBUTES,
            payload: crate::zcl::write_attribute_payload(
                attr,
                ty,
                if ty == types::UINT16 {
                    &bytes
                } else {
                    &bytes[..1]
                },
            ),
        });
    };
    let ct = capabilities & 0x10 != 0;
    let xy = capabilities & 0x08 != 0;
    let integer = |key: &str, default, max| -> Result<u16> {
        match message.get(key).filter(|value| !value.is_null()) {
            None => Ok(default),
            Some(value) => value
                .as_u64()
                .filter(|n| *n <= max)
                .map(|n| n as u16)
                .ok_or_else(|| anyhow::anyhow!("{key} is out of range")),
        }
    };
    write(
        cluster::ON_OFF,
        0x4003,
        types::ENUM8,
        match mode {
            "off" => 0,
            "recover" => 255,
            _ => 1,
        },
        None,
    );
    if mode == "off" {
        return Ok(PowerOn { writes, state });
    }
    let level = if mode == "recover" {
        255
    } else {
        integer("hue_power_on_brightness", 254, 255)?.min(254)
    };
    write(cluster::LEVEL, 0x4000, types::UINT8, level, None);
    if supports_color {
        let temperature = message
            .get("hue_power_on_color_temperature")
            .filter(|value| !value.is_null());
        let color = message
            .get("hue_power_on_color")
            .filter(|value| !value.is_null());
        let mut coordinates = xy.then_some((0xffff, 0xffff));
        if mode == "recover" {
            if ct {
                write(cluster::COLOR, 0x4010, types::UINT16, 0xffff, None);
            }
        } else if temperature.is_some() && color.is_some() {
            // Upstream writes on/off and brightness, then leaves conflicting color fields alone.
            return Ok(PowerOn { writes, state });
        } else if temperature.is_some() {
            write(
                cluster::COLOR,
                0x4010,
                types::UINT16,
                integer("hue_power_on_color_temperature", 366, 65535)?,
                None,
            );
        } else {
            if ct {
                write(cluster::COLOR, 0x4010, types::UINT16, 366, None);
            }
            if let Some(color) = color {
                let rgb = crate::light_color::hex_rgb(
                    color
                        .as_str()
                        .ok_or_else(|| anyhow::anyhow!("expected a Hue RGB hex color"))?,
                )?;
                let (x, y) = crate::light_color::rgb_to_xy(rgb, false);
                let pair = ((x * 65535.0).round() as u16, (y * 65535.0).round() as u16);
                coordinates = Some(pair);
                state = json!({"x":pair.0,"y":pair.1});
            }
        }
        if let Some((x, y)) = coordinates {
            write(cluster::COLOR, 3, types::UINT16, x, Some(SIGNIFY));
            write(cluster::COLOR, 4, types::UINT16, y, Some(SIGNIFY));
        }
    }
    Ok(PowerOn { writes, state })
}

pub(crate) struct AtomicLight {
    pub frames: Vec<CommandFrame>,
    pub state: Vec<(&'static str, serde_json::Value)>,
    pub refresh: bool,
}

pub(crate) fn has_light_profile(device: &crate::store::Device) -> bool {
    has_effect(crate::devices::feature_snapshot(device).as_ref())
}

pub(crate) fn has_effect(features: &[Feature]) -> bool {
    features.iter().any(|feature| matches!(
        feature.source, Source::Command(Command::HueEffect | Command::HueColorEffect)
    ))
}

pub(crate) fn can_use_native_light(device: &crate::store::Device) -> bool {
    device.endpoint_with(HUE_EFFECT_CLUSTER).is_some() && has_light_profile(device)
}

fn effect_speed(value: &serde_json::Value) -> f64 {
    // Philips2's upstream converter converts to Number and writes a Uint8.
    // Its NaN path writes zero; keep that coercion local to this field.
    let speed = match value {
        serde_json::Value::Bool(enabled) => f64::from(u8::from(*enabled)),
        serde_json::Value::String(text) => text.trim().parse().unwrap_or(0.0),
        _ => value.as_f64().unwrap_or(0.0),
    };
    if speed.is_nan() { 0.0 } else { speed.clamp(0.0, 1.0) }
}

pub(crate) fn atomic_light(
    message: &serde_json::Map<String, serde_json::Value>,
    device: &crate::store::Device,
    limits: (Option<f64>, Option<f64>),
) -> Result<AtomicLight> {
    use serde_json::{Value, json};
    let (min, max) = limits;
    let number = |key: &str| -> Result<Option<f64>> {
        message
            .get(key)
            .filter(|value| !value.is_null())
            .map(|value| {
                value
                    .as_f64()
                    .or_else(|| value.as_str()?.parse().ok())
                    .filter(|n| n.is_finite())
                    .ok_or_else(|| anyhow::anyhow!("{key} must be numeric"))
            })
            .transpose()
    };
    let mut flags: u16 = 0;
    let mut fields = Vec::with_capacity(14);
    let mut state = Vec::new();
    if let Some(value) = message.get("state").filter(|value| !value.is_null()) {
        let text = value
            .as_str()
            .ok_or_else(|| anyhow::anyhow!("state must be ON, OFF or TOGGLE"))?;
        let on = match text.to_ascii_lowercase().as_str() {
            "on" => true,
            "off" => false,
            "toggle" => device.state.get("on").and_then(Value::as_bool) != Some(true),
            _ => bail!("state must be ON, OFF or TOGGLE"),
        };
        flags |= 1;
        fields.push(u8::from(on));
        state.push(("on", json!(on)));
    }
    let brightness = number("brightness")?
        .or(number("brightness_percent")?.map(|n| (n * 255.0 / 100.0).round()))
        .map(|value| value.clamp(1.0, 254.0) as u8);
    let preset = message.get("color_temp").and_then(Value::as_str)
        .and_then(|text| common::color_temp_preset(text, min, max));
    let temperature = if let Some(percent) = number("color_temp_percent")? {
        let minimum = min.unwrap_or(154.0);
        Some((minimum + percent * (max.unwrap_or(500.0) - minimum) / 100.0).round())
    } else if preset.is_some() {
        preset
    } else {
        number("color_temp")?
    };
    if temperature.is_some_and(|value| !(0.0..=65535.0).contains(&value)) {
        bail!("Philips2 color temperature is out of range");
    }
    let xy = message
        .get("effect_color")
        .filter(|value| !value.is_null())
        .or_else(|| message.get("color").filter(|value| !value.is_null()))
        .map(crate::light_color::philips_xy)
        .transpose()?;
    let reapply = message
        .get("effect_color")
        .is_some_and(|value| !value.is_null())
        || (!message.contains_key("effect")
            && (xy.is_some() || temperature.is_some())
            && device
                .options
                .get("effect_color_mode")
                .and_then(Value::as_str)
                == Some("update"));
    let effect = reapply
        .then(|| device.state.get("effect").and_then(Value::as_str))
        .flatten()
        .and_then(|active| HUE_EFFECTS.iter().find(|(name, _)| *name == active));
    if let Some(level) = brightness {
        state.push(("level", json!(level)));
        if effect.is_none() {
            flags |= 2;
            fields.push(level);
        }
    }
    if let Some(value) = temperature {
        flags |= 4;
        fields.extend((value as u16).to_le_bytes());
        state.push(("color_temp", json!(value)));
        state.push(("color_mode", json!("color_temp")));
    }
    if let Some((x, y)) = xy {
        flags |= 8;
        fields.extend(((x * 65535.0) as u16).to_le_bytes());
        fields.extend(((y * 65535.0) as u16).to_le_bytes());
        state.push(("color", json!({"x":x,"y":y})));
        if temperature.is_none() || message.contains_key("effect_color") {
            state.push(("color_mode", json!("xy")));
        }
    }
    let fade =
        number("transition")?.or_else(|| device.options.get("transition").and_then(Value::as_f64));
    if let Some(seconds) = fade {
        flags |= 16;
        fields.extend(((seconds * 10.0).round().clamp(0.0, 65535.0) as u16).to_le_bytes());
    }
    if let Some(&(name, id)) = effect {
        flags |= 32;
        fields.push(id);
        state.push(("effect", json!(name)));
    } else if (xy.is_some() || temperature.is_some()) && !message.contains_key("effect") {
        state.push(("effect", json!("none")));
    }
    if let Some(value) = message.get("effect_speed").filter(|value| !value.is_null()) {
        flags |= 0x80;
        let speed = effect_speed(value);
        fields.push((speed * 255.0) as u8);
        state.push(("effect_speed", json!(speed)));
    }
    let scale = number("gradient_scale")?;
    let offset = number("gradient_offset")?;
    if scale.is_some() || offset.is_some() {
        flags |= 0x40;
        fields.extend(
            [scale.unwrap_or(1.0), offset.unwrap_or_default()]
                .map(|value| (value * 8.0).round().clamp(0.0, 255.0) as u8),
        );
    }
    let mut frames = Vec::new();
    if flags != 0 {
        let mut payload = flags.to_le_bytes().to_vec();
        payload.extend(fields);
        frames.push(hue_frame(payload));
    }
    if let Some(level) = brightness.filter(|_| effect.is_some()) {
        frames.push(hue_frame(vec![2, 0, level]));
    }
    Ok(AtomicLight {
        frames,
        state,
        refresh: effect.is_some(),
    })
}

const GRADIENT_MAX: (f64, f64) = (0.7347, 0.8264);
pub(crate) const GRADIENT_STYLES: &[&str] = &["linear", "scattered", "mirrored"];

pub(super) fn gradient_scene(value: &serde_json::Value) -> Result<CommandFrame> {
    let name = value
        .as_str()
        .ok_or_else(|| anyhow::anyhow!("gradient scene must be a name"))?;
    let id = super::hue_gradient_scenes::NAMES
        .iter()
        .position(|candidate| *candidate == name)
        .ok_or_else(|| anyhow::anyhow!("unknown Hue gradient scene"))?;
    Ok(hue_frame(super::hue_gradient_scenes::PAYLOADS[id].to_vec()))
}

pub(super) fn gradient_scene_feature() -> Feature {
    Feature::new(
        "gradient_scene",
        "Gradient scene",
        Kind::Enum {
            values: EnumLabels::Static(super::hue_gradient_scenes::NAMES),
        },
        Place::Config,
        Source::Command(Command::HueGradientScene),
    )
    .describe("Recall a built-in Hue gradient preset")
}

pub(crate) fn effect_message(
    message: &serde_json::Map<String, serde_json::Value>,
) -> Result<Option<(CommandFrame, String, Option<f64>)>> {
    let Some(name) = message.get("effect").and_then(serde_json::Value::as_str) else {
        return Ok(None);
    };
    let Some(&(name, id)) = HUE_EFFECTS
        .iter()
        .find(|(effect, _)| effect.eq_ignore_ascii_case(name))
    else {
        return Ok(None);
    };
    let color = message
        .get("color")
        .filter(|value| !value.is_null())
        .map(crate::light_color::philips_xy)
        .transpose()?;
    let speed = message.get("effect_speed").filter(|value| !value.is_null()).map(effect_speed);
    if color.is_none() && speed.is_none() {
        return Ok(None);
    }
    let flags: u16 =
        0x21 | if color.is_some() { 8 } else { 0 } | if speed.is_some() { 128 } else { 0 };
    let mut payload = flags.to_le_bytes().to_vec();
    payload.push(1);
    if let Some((x, y)) = color {
        payload.extend(((x * 65535.0) as u16).to_le_bytes());
        payload.extend(((y * 65535.0) as u16).to_le_bytes());
    }
    payload.push(id);
    if let Some(speed) = speed {
        payload.push((speed * 255.0) as u8);
    }
    Ok(Some((hue_frame(payload), name.to_owned(), speed)))
}

pub(super) fn gradient_frame(value: &serde_json::Value) -> Result<CommandFrame> {
    let colors = value
        .as_array()
        .or_else(|| value.get("colors")?.as_array())
        .ok_or_else(|| anyhow::anyhow!("gradient requires an array of RGB colors"))?;
    anyhow::ensure!(
        (1..=9).contains(&colors.len()),
        "gradient requires 1 to 9 colors"
    );
    let transition = match value.get("transition") {
        None => 0.4,
        Some(value) => value
            .as_f64()
            .or_else(|| value.as_str()?.parse().ok())
            .filter(|duration| duration.is_finite())
            .ok_or_else(|| anyhow::anyhow!("gradient transition must be numeric"))?,
    };
    let fade = (transition * 10.0).round().clamp(0.0, 65535.0) as u16;
    let style = value
        .get("style")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("linear");
    let style = GRADIENT_STYLES
        .iter()
        .position(|name| name.eq_ignore_ascii_case(style))
        .ok_or_else(|| anyhow::anyhow!("unknown gradient style"))? as u8
        * 2;
    let count = colors.len() as u8;
    let mut payload = Vec::with_capacity(11 + colors.len() * 3);
    payload.extend([0x50, 0x01]);
    payload.extend(fade.to_le_bytes());
    payload.extend([4 + 3 * count, count << 4, style, 0, 0]);
    for color in colors.iter().rev() {
        let rgb = crate::light_color::hex_rgb(color.as_str().unwrap_or_default())?;
        let (x, y) = crate::light_color::rgb_to_xy(rgb, false);
        let x = (x * 4095.0 / GRADIENT_MAX.0).round().clamp(0.0, 4095.0) as u16;
        let y = (y * 4095.0 / GRADIENT_MAX.1).round().clamp(0.0, 4095.0) as u16;
        payload.extend([
            x as u8,
            ((y as u8 & 0x0f) << 4) | ((x >> 8) as u8),
            (y >> 4) as u8,
        ]);
    }
    payload.extend([count << 3, 0]);
    Ok(hue_frame(payload))
}

fn xy_hex(x: f64, y: f64) -> String {
    if y == 0.0 {
        return "#000000".into();
    }
    let z = (1.0 - x - y) / y;
    let x = x / y;
    let mut rgb = [
        x * 1.656492 - 0.354851 - z * 0.255038,
        -x * 0.707196 + 1.655397 + z * 0.036152,
        x * 0.051713 - 0.121364 + z * 1.01153,
    ];
    let strongest = rgb.iter().copied().fold(1.0, f64::max);
    if strongest > 1.0 && rgb.iter().filter(|value| **value == strongest).count() == 1 {
        rgb.iter_mut().for_each(|value| *value /= strongest);
    }
    let [r, g, b] = rgb.map(|value| (value.clamp(0.0, 1.0) * 255.0).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Decode Philips2 attribute state in wire order (gradient precedes speed and parameters).
pub(crate) fn effect_report(
    cluster: u16,
    manufacturer: Option<u16>,
    payload: &[u8],
) -> Option<serde_json::Value> {
    use serde_json::json;
    if cluster != HUE_EFFECT_CLUSTER || manufacturer != Some(SIGNIFY) {
        return None;
    }
    let flags = u16::from_le_bytes(payload.get(..2)?.try_into().ok()?);
    if flags & !0x01ff != 0 {
        return None;
    }
    let mut data = payload.get(2..)?;
    let mut take = |n| {
        let (head, tail) = data.split_at_checked(n)?;
        data = tail;
        Some(head)
    };
    let mut out = serde_json::Map::new();
    if flags & 1 != 0 {
        out.insert("on".into(), json!(take(1)?[0] != 0));
    }
    if flags & 2 != 0 {
        out.insert("level".into(), json!(take(1)?[0]));
    }
    if flags & 4 != 0 {
        out.insert(
            "color_temp".into(),
            json!(u16::from_le_bytes(take(2)?.try_into().ok()?)),
        );
        out.insert("color_mode".into(), json!("color_temp"));
    }
    if flags & 8 != 0 {
        let xy = take(4)?;
        out.insert(
            "color".into(),
            json!({
                "x": f64::from(u16::from_le_bytes([xy[0], xy[1]])) / 65535.0,
                "y": f64::from(u16::from_le_bytes([xy[2], xy[3]])) / 65535.0,
            }),
        );
        out.insert("color_mode".into(), json!("xy"));
    }
    if flags & 16 != 0 {
        out.insert(
            "transition".into(),
            json!(f64::from(u16::from_le_bytes(take(2)?.try_into().ok()?)) / 10.0),
        );
    }
    if flags & 32 != 0 {
        let effect = take(1)?[0];
        let name = match effect {
            0 => "none".to_owned(),
            _ => HUE_EFFECTS
                .iter()
                .find(|(_, id)| *id == effect)
                .map_or_else(
                    || format!("unknown_0x{effect:x}"),
                    |(name, _)| (*name).to_owned(),
                ),
        };
        out.insert("effect".into(), json!(name));
    }
    if flags & 0x100 != 0 {
        let size = usize::from(take(1)?[0]);
        let gradient = take(size)?;
        let count = usize::from(*gradient.first()? >> 4);
        if count > 9 || size != 4 + count * 3 {
            return None;
        }
        let style = match gradient[1] {
            2 => "scattered",
            4 => "mirrored",
            _ => "linear",
        };
        let mut xy = Vec::with_capacity(count);
        let mut rgb = Vec::with_capacity(count);
        for color in gradient[4..].chunks_exact(3) {
            let x = f64::from(u16::from(color[0]) | (u16::from(color[1] & 15) << 8)) / 4095.0
                * GRADIENT_MAX.0;
            let y = f64::from((u16::from(color[2]) << 4) | u16::from(color[1] >> 4)) / 4095.0
                * GRADIENT_MAX.1;
            xy.push(json!({"x":x, "y":y}));
            rgb.push(xy_hex(x, y));
        }
        out.insert("gradient".into(), json!(rgb));
        out.insert("gradient_xy".into(), json!(xy));
        out.insert("gradient_style".into(), json!(style));
    }
    if flags & 128 != 0 {
        out.insert("effect_speed".into(), json!(f64::from(take(1)?[0]) / 255.0));
    }
    if flags & 64 != 0 {
        let params = take(2)?;
        out.insert("gradient_scale".into(), json!(f64::from(params[0]) / 8.0));
        out.insert("gradient_offset".into(), json!(f64::from(params[1]) / 8.0));
    }
    if !data.is_empty() {
        return None;
    }
    out.insert(
        "philips_raw".into(),
        json!(
            payload
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>()
        ),
    );
    Some(serde_json::Value::Object(out))
}

/// The effect state Zigbee2MQTT keeps: Hue effects by name, stops as "none"; the short
/// ZCL effects leave no state
pub fn effect_state(name: &str) -> Option<&'static str> {
    if matches!(
        name,
        "none" | "stop_hue_effect" | "finish_effect" | "stop_effect"
    ) {
        return Some("none");
    }
    HUE_EFFECTS
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(n, _)| *n)
}

const EFFECT: Feature = Feature::new(
    "effect",
    "Effect",
    Kind::Enum {
        values: EnumLabels::Static(EFFECTS),
    },
    Place::Config,
    Source::Command(Command::HueEffect),
)
.describe("Triggers an effect on the light (e.g. make light blink for a few seconds)");

// ---- White ambiance lights ----

/// Zigbee2MQTT's color temperature presets for a range; for these lights all five fall
/// inside it
const fn color_temp_presets(coolest: i64, warmest: i64) -> [Preset; 5] {
    [
        Preset {
            name: "coolest",
            raw: coolest,
            description: "Coolest temperature supported",
        },
        Preset {
            name: "cool",
            raw: 250,
            description: "Cool temperature (250 mireds / 4000 Kelvin)",
        },
        Preset {
            name: "neutral",
            raw: 370,
            description: "Neutral temperature (370 mireds / 2700 Kelvin)",
        },
        Preset {
            name: "warm",
            raw: 454,
            description: "Warm temperature (454 mireds / 2200 Kelvin)",
        },
        Preset {
            name: "warmest",
            raw: warmest,
            description: "Warmest temperature supported",
        },
    ]
}

const fn startup_presets(presets: [Preset; 5]) -> [Preset; 6] {
    [
        presets[0],
        presets[1],
        presets[2],
        presets[3],
        presets[4],
        Preset {
            name: "previous",
            raw: 0xFFFF,
            description: "Restore previous color_temp on cold power on",
        },
    ]
}

/// `philips.m.light({colorTemp: {range}})` + `m.identify()`
const fn white_ambiance(
    min: f64,
    max: f64,
    presets: &'static [Preset],
    startup: &'static [Preset],
) -> [Feature; 11] {
    [
        common::ON_OFF,
        common::brightness(2.0),
        common::color_temp(min, max, presets),
        common::COLOR_TEMP_MIN,
        common::COLOR_TEMP_MAX,
        common::color_temp_startup(min, max, startup),
        common::POWER_ON_BEHAVIOR,
        // Not exposed by Zigbee2MQTT for these models, but the lights report them (the
        // transition times and on_level they do not support)
        level_config::CURRENT_LEVEL_STARTUP,
        level_config::EXECUTE_IF_OFF,
        EFFECT,
        common::IDENTIFY,
    ]
}

static LTA009_PRESETS: [Preset; 5] = color_temp_presets(153, 454);
static LTA009_STARTUP: [Preset; 6] = startup_presets(color_temp_presets(153, 454));
static LTA009_FEATURES: [Feature; 11] =
    white_ambiance(153.0, 454.0, &LTA009_PRESETS, &LTA009_STARTUP);

static LTA005_PRESETS: [Preset; 5] = color_temp_presets(222, 454);
static LTA005_STARTUP: [Preset; 6] = startup_presets(color_temp_presets(222, 454));
static LTA005_FEATURES: [Feature; 11] =
    white_ambiance(222.0, 454.0, &LTA005_PRESETS, &LTA005_STARTUP);

/// `philips.m.light()` + `m.identify()`: dimmable white, no color temperature
static WHITE_FEATURES: [Feature; 7] = [
    common::ON_OFF,
    common::brightness(2.0),
    common::POWER_ON_BEHAVIOR,
    // As for the white ambiance lights: reported though Zigbee2MQTT does not expose them
    level_config::CURRENT_LEVEL_STARTUP,
    level_config::EXECUTE_IF_OFF,
    EFFECT,
    common::IDENTIFY,
];

pub(super) fn white_features(color_temp_min: Option<u16>) -> &'static [Feature] {
    match color_temp_min {
        Some(153) => &LTA009_FEATURES,
        Some(222) => &LTA005_FEATURES,
        _ => &WHITE_FEATURES,
    }
}

// ---- RDM001: Hue wall switch module ----

/// Signify's basic cluster attribute: how the connected switches are wired
const DEVICE_MODE: Feature = Feature::new(
    "device_mode",
    "Device mode",
    Kind::Enum {
        values: EnumLabels::Static(&[
            "single_rocker",
            "single_push_button",
            "dual_rocker",
            "dual_push_button",
        ]),
    },
    Place::Config,
    Source::Attr {
        cluster: cluster::BASIC,
        attr: 0x0034,
        ty: types::ENUM8,
        conv: Conv::Enum(&[
            (0, "single_rocker"),
            (1, "single_push_button"),
            (2, "dual_rocker"),
            (3, "dual_push_button"),
        ]),
        write: Write::Attribute,
        report: None,
        manufacturer: Some(SIGNIFY),
    },
)
// Zigbee2MQTT has no description for this one
.describe("The switches connected to the module: one or two, rockers or push buttons");

pub(super) const WALL_SWITCH_FEATURES: &[Feature] = &[
    common::BATTERY,
    common::action(
        &[
            "left_press",
            "left_press_release",
            "right_press",
            "right_press_release",
            "left_hold",
            "left_hold_release",
            "right_hold",
            "right_hold_release",
            "toggle",
            "brightness_move_up",
            "brightness_move_down",
            "brightness_stop",
        ],
        &[
            Action::HueButtons(&[(1, "left"), (2, "right")]),
            Action::Toggle,
            Action::BrightnessMove,
        ],
    ),
    DEVICE_MODE,
];

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::{Access, definition, features};
    use crate::store::Device;
    use serde_json::json;

    fn lamp() -> Device {
        let mut device = Device::new("00:17:88:01:0b:1d:bc:29".into(), 0x1234);
        device.model = Some("LTA009".into());
        device
    }

    fn feature(key: &str) -> Feature {
        features(&lamp())
            .into_iter()
            .find(|f| f.key == key)
            .unwrap()
    }

    #[test]
    fn atomic_commands_enforce_wire_bounds_without_integer_wraparound() {
        let device = lamp();
        let payload = |message: serde_json::Value| {
            atomic_light(
                message.as_object().unwrap(),
                &device,
                (Some(153.0), Some(500.0)),
            )
            .map(|value| value.frames[0].payload.clone())
        };
        assert_eq!(
            payload(json!({"brightness":-1, "transition":-1})).unwrap(),
            [0x12, 0, 1, 0, 0]
        );
        assert_eq!(
            payload(json!({"brightness":255, "transition":6553.6})).unwrap(),
            [0x12, 0, 254, 255, 255]
        );
        assert_eq!(
            payload(json!({"color_temp":65535})).unwrap(),
            [4, 0, 255, 255]
        );
        assert!(payload(json!({"color_temp":65536})).is_err());
        assert!(payload(json!({"color_temp":-1})).is_err());
        assert_eq!(payload(json!({"effect_speed":"NaN"})).unwrap(), [0x80, 0, 0]);
        assert!(payload(json!({"state":true,"brightness":100})).is_err());
        assert!(payload(json!({"color":{"x":1.001,"y":0.5}})).is_err());
        assert_eq!(
            payload(json!({"effect_speed":2,"gradient_scale":32,"gradient_offset":-1})).unwrap(),
            [0xc0, 0, 255, 255, 0]
        );
    }

    #[test]
    fn mqtt_effect_speed_preserves_uint8_thresholds() {
        let device = crate::store::Device::new("00:00:00:00:00:00:00:01".into(), 1);
        let message: serde_json::Map<String, serde_json::Value> =
            serde_json::from_str(r#"{"effect_speed":0.011764705882352941}"#).unwrap();
        let result = atomic_light(&message, &device, (None, None)).unwrap();
        assert_eq!(result.frames[0].payload, [0x80, 0, 3]);
    }

    #[test]
    fn rejects_truncated_gradient_and_preserves_the_wire_style() {
        let frame = gradient_frame(
            &json!({"colors":["#ff0000","#0000ff"],"style":"scattered","transition":1}),
        )
        .unwrap();
        assert_eq!(&frame.payload[..9], &[0x50, 0x01, 10, 0, 10, 0x20, 2, 0, 0]);
        let decoded = effect_report(frame.cluster, frame.manufacturer, &frame.payload).unwrap();
        assert_eq!(decoded["gradient_style"], "scattered");
        assert_eq!(decoded["transition"], 1.0);
        for length in 0..frame.payload.len() {
            assert!(
                effect_report(frame.cluster, frame.manufacturer, &frame.payload[..length])
                    .is_none()
            );
        }
    }

    #[test]
    fn found_by_model() {
        for model in [
            "LTA009",
            "LTA005",
            "LWA017",
            "RDM001",
            "RDM004",
            "9290030171",
        ] {
            let mut device = lamp();
            device.model = Some(model.into());
            assert_eq!(
                crate::devices::definition_info(&device).unwrap().source,
                "generated"
            );
            assert!(crate::devices::native_definition(&device).is_none());
            let def = definition(&device).unwrap();
            let (expected, binds) = match model {
                "LTA009" => (white_features(Some(153)), &[][..]),
                "LTA005" => (white_features(Some(222)), &[][..]),
                "LWA017" => (white_features(None), &[][..]),
                _ => (WALL_SWITCH_FEATURES, &[0x0006, 0xfc00][..]),
            };
            assert_eq!(json!(def.features), json!(expected));
            assert_eq!(&*def.binds, binds);
            assert!(!def.tuya_time_since_2000);
        }
    }

    /// The bytes of Zigbee2MQTT's `hueEffects` table
    #[test]
    fn hue_effects_match_zigbee2mqtt() {
        let candle = effect_frames("candle").unwrap();
        assert_eq!(candle, [hue_frame(vec![0x21, 0x00, 0x01, 0x01])]);
        assert_eq!(
            effect_frames("enchant").unwrap()[0].payload,
            [0x21, 0x00, 0x01, 0x11]
        );
        assert_eq!(
            effect_frames("none").unwrap(),
            [hue_frame(vec![0x20, 0x00, 0x00])]
        );
        let stop = effect_frames("stop_effect").unwrap();
        assert_eq!(stop[1], common::trigger_effect_frame(0xFF));
        assert_eq!(
            effect_frames("channel_change").unwrap(),
            [common::trigger_effect_frame(0x0B)]
        );
        assert!(effect_frames("fireplace").is_err());
        for name in EFFECTS {
            assert!(effect_frames(name).is_ok(), "{name}");
        }
        assert_eq!(effect_state("sunset"), Some("sunset"));
        assert_eq!(effect_state("finish_effect"), Some("none"));
        assert_eq!(effect_state("blink"), None);
    }

    #[test]
    fn commands_are_write_only() {
        assert_eq!(feature("effect").access, Access::Write);
        assert_eq!(feature("identify").access, Access::Write);
        assert!(
            feature("identify")
                .validate(&lamp(), json!("identify"))
                .is_ok()
        );
        assert!(
            feature("effect")
                .validate(&lamp(), json!("rainbow"))
                .is_err()
        );
    }

    #[test]
    fn special_presets_show_by_name() {
        let startup = feature("color_temp_startup");
        assert_eq!(startup.decode_int(0xFFFF), Some(json!("previous")));
        // Inside the range a preset is only a shortcut: the number stays
        assert_eq!(startup.decode_int(153), Some(json!(153.0)));
        assert_eq!(
            feature("current_level_startup").decode_int(0),
            Some(json!("minimum"))
        );
        assert_eq!(
            feature("current_level_startup").decode_int(255),
            Some(json!("previous"))
        );
        assert_eq!(
            level_config::ON_LEVEL.decode_int(255),
            Some(json!("previous"))
        );
        assert_eq!(
            level_config::ON_TRANSITION_TIME.decode_int(0xFFFF),
            Some(json!("disabled"))
        );
        assert_eq!(
            level_config::ON_TRANSITION_TIME.decode_int(15),
            Some(json!(1.5))
        );
    }

    #[test]
    fn presets_validate_and_encode() {
        let device = lamp();
        let startup = feature("color_temp_startup");
        assert_eq!(
            startup.validate(&device, json!("previous")).unwrap(),
            json!("previous")
        );
        assert_eq!(startup.encode(&json!("previous")).unwrap(), 0xFFFF);
        // A shortcut is written as its value
        assert_eq!(
            startup.validate(&device, json!("neutral")).unwrap(),
            json!(370.0)
        );
        assert!(startup.validate(&device, json!("bogus")).is_err());
        assert_eq!(
            feature("color_temp")
                .validate(&device, json!("coolest"))
                .unwrap(),
            json!(153.0)
        );
        let off = &level_config::OFF_TRANSITION_TIME;
        assert_eq!(
            off.encode(&off.validate(&device, json!(2.5)).unwrap())
                .unwrap(),
            25
        );
        assert_eq!(off.encode(&json!("disabled")).unwrap(), 0xFFFF);
        assert!(off.validate(&device, json!(6553.5)).is_err());
    }

    #[test]
    fn filament_globe_has_its_own_range() {
        let mut device = lamp();
        device.model = Some("LTA005".into());
        assert_eq!(
            crate::devices::definition_info(&device).unwrap().source,
            "generated"
        );
        let ct = features(&device)
            .into_iter()
            .find(|f| f.key == "color_temp")
            .unwrap();
        assert_eq!(
            ct.validate(&device, json!("coolest")).unwrap(),
            json!(222.0)
        );
        assert!(ct.validate(&device, json!(153)).is_err());
    }

    #[test]
    fn wall_switch_mode_is_manufacturer_specific() {
        let mut device = lamp();
        device.model = Some("RDM001".into());
        let mode = features(&device)
            .into_iter()
            .find(|f| f.key == "device_mode")
            .unwrap();
        let Source::Attr { manufacturer, .. } = mode.source else {
            panic!()
        };
        assert_eq!(manufacturer, Some(SIGNIFY));
        assert_eq!(mode.encode(&json!("dual_rocker")).unwrap(), 2);
        let action = features(&device)
            .into_iter()
            .find(|f| f.key == "action")
            .unwrap();
        assert_eq!(action.access, Access::Read);
    }

    #[test]
    fn brightness_starts_at_two() {
        assert!(feature("level").validate(&lamp(), json!(1)).is_err());
        assert!(feature("level").validate(&lamp(), json!(2)).is_ok());
    }

    #[test]
    fn white_bulb_has_no_color_temperature() {
        let mut device = lamp();
        device.model = Some("LWA017".into());
        assert_eq!(
            crate::devices::definition_info(&device).unwrap().source,
            "generated"
        );
        let keys: Vec<_> = features(&device).into_iter().map(|f| f.key).collect();
        assert_eq!(
            keys,
            [
                "on",
                "level",
                "power_on_behavior",
                "current_level_startup",
                "execute_if_off",
                "effect",
                "identify"
            ]
        );
    }
}
