//! The Zigbee hub: brings up the stack, handles incoming traffic, interviews joining
//! devices and sends the user's commands.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use serde::Serialize;
use serde_json::{Value as Json, json};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use tracing::{debug, info, warn};

use ziggurat_driver::runtime::{TokioRuntime, TokioSpawner};
use ziggurat_driver::zigbee_stack::{
    ApsAck, DeviceLeaveReason, NwkDeviceType, RouteDirective, Tunables,
    TxPriority, ZigbeeNotification, ZigbeeStack,
};
use ziggurat_driver::ziggurat_ieee_802154::{Psdu, types::{Eui64, Nwk}};
use ziggurat_driver::ziggurat_zigbee::zcl::application::Application;
use ziggurat_phy::{ExclusiveRadio, RadioPhy, TxFrame};

use crate::devices::{self, Card, CommandFrame, Feature, Kind, Source, TimeBase, Write};
use crate::radio::RcpPhy;
use crate::store::{
    self, Device, Persisted, eui64_to_string, parse_eui64,
};
use crate::zcl::{self, ReportConfig, Value, cluster, types};
use crate::{tuya, zdo};

pub mod reporting;
mod scenes;
mod ota;
mod network;

/// The coordinator's own endpoint; bindings and reports arrive here
pub const HUB_ENDPOINT: u8 = 1;
const HA_PROFILE: u16 = 0x0104;
const ZDO_PROFILE: u16 = 0x0000;
const GREEN_POWER_PROFILE: u16 = 0xA1E0;
const GREEN_POWER_ENDPOINT: u8 = 242;
/// NWK radius; 0 would make the first relay drop the frame
const RADIUS: u8 = 30;
const INTERVIEW_BASIC_ATTRIBUTES: &[u16] = &[0x0004, 0x0000, 0x0001, 0x0005, 0x0007, 0xFFFE, 0x4000];
const SAVE_DELAY: Duration = Duration::from_secs(5);
const AVAILABILITY_CHECK: Duration = Duration::from_secs(30);
// A repeated Device_annce should not make a sleepy sensor send its whole state twice.
const TUYA_ANNOUNCE_DEBOUNCE: Duration = Duration::from_secs(5);

/// Puts `patch` into `target`: objects merge key by key, anything else replaces
fn merge_json(target: &mut Json, patch: Json) {
    match (target, patch) {
        (Json::Object(target), Json::Object(patch)) => {
            for (key, value) in patch {
                merge_json(target.entry(key).or_insert(Json::Null), value);
            }
        }
        (target, patch) => *target = patch,
    }
}

/// Zigbee2MQTT's availability: no message for longer than the device type's limit
fn offline(settings: &store::Settings, device: &Device) -> bool {
    let Some(seen) = device.last_seen else {
        return false;
    };
    let minutes = if device.rx_on_when_idle {
        settings.availability_mains_minutes
    } else {
        settings.availability_battery_minutes
    };
    now_unix().saturating_sub(seen) > u64::from(minutes) * 60
}
const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
/// A sleepy device only receives a request at its next poll
const SLEEPY_REPLY_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_PERMIT_SECONDS: u8 = 254;
/// Fast poll duration requested in the check-in response (quarter seconds): 20 s
const FAST_POLL_QUARTER_SECONDS: u16 = 80;
/// How long writes to a sleepy device are attempted right away, and the reply wait of each
/// attempt (the parent keeps the frame 7.68 s, then the device answers)
const EAGER_WRITE_WINDOW: Duration = Duration::from_secs(60);
const EAGER_WRITE_WAIT: Duration = Duration::from_secs(10);
/// How long a write waits for another write to the same device to finish
const SLOT_WAIT: Duration = Duration::from_secs(3);
/// How long a request to a sleepy device (leave, bind) is repeated before giving up
const SLEEPY_REQUEST_WINDOW: Duration = Duration::from_secs(30);
/// Attributes per read request, so the response fits in one frame
const READ_CHUNK: usize = 4;
const SECONDS_1970_TO_2000: u64 = 946_684_800;

pub struct Options {
    pub device: String,
    pub baudrate: u32,
    pub state_path: PathBuf,
    pub channel: u8,
    pub tx_power: i8,
    /// Diagnostics: put the radio in promiscuous mode and log MAC command frames
    pub sniff: bool,
    pub flow_control: crate::radio::Flow,
    pub logging: Arc<crate::logging::Logging>,
    pub ota: crate::config::Ota,
    pub config_path: PathBuf,
    pub startup_overrides: Vec<&'static str>,
    pub log_override: bool,
    pub default_log_filter: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Event {
    Device { device: DeviceView },
    Removed { ieee: String },
    PermitJoin { remaining: u64 },
    /// The hub settings changed (the UI reloads them)
    Settings,
    /// Groups were created, renamed, deleted or changed members
    Groups { groups: Vec<store::Group> },
    /// Confirmed scene metadata changed; clients refresh their scene lists.
    Scenes,
    /// A button press or other command the device sent (Zigbee2MQTT's `action`)
    Action {
        ieee: String,
        name: String,
        key: String,
        action: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_group: Option<u16>,
        #[serde(skip_serializing_if = "Option::is_none")]
        action_rate: Option<Option<u8>>,
    },
}

#[derive(Debug, Clone, Serialize)]
pub struct DeviceView {
    #[serde(flatten)]
    pub device: Device,
    pub card: Card,
    /// Vendor and description of the matched definition (as in Zigbee2MQTT)
    #[serde(skip_serializing_if = "Option::is_none")]
    pub definition: Option<devices::DefinitionInfo>,
    /// The UI schema: the device's features
    pub features: devices::Shared<[Feature]>,
    pub interviewing: bool,
    pub ota_supported: bool,
    /// A sleepy device to be interviewed when it wakes up
    pub waiting_for_wake: bool,
    /// Features to write when the device wakes up
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending: Vec<String>,
    /// Reporting attributes to read when the device wakes up
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub pending_reporting_reads: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub reporting_fields: Vec<Json>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub measurement_poll_interval: Option<i64>,
    /// No message for longer than the availability limit
    pub offline: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum PendingKey {
    Zdo { cluster: u16, tsn: u8 },
    Zcl { nwk: u16, seq: u8, ep: u8, cluster: u16 },
    OtaVersion { ieee: [u8; 8], ep: u8 },
}

struct PendingReply {
    sender: oneshot::Sender<Vec<u8>>,
    request: Option<zcl::Header>,
}

// A report uses the device's own sequence counter. It can collide with an
// outstanding write, and must never consume its reply channel.
fn answers_zcl(request: zcl::Header, response: zcl::Header, body: &[u8]) -> bool {
    use zcl::cmd::*;
    if !response.server_to_client() || response.seq != request.seq ||
        response.manufacturer != request.manufacturer || response.frame_control & 3 > 1 {
        return false;
    }
    if !response.cluster_specific() && response.command == DEFAULT_RSP {
        return body.len() == 2 && body[0] == request.command;
    }
    if request.cluster_specific() || response.cluster_specific() {
        return request.cluster_specific() && response.cluster_specific() && request.command == response.command;
    }
    matches!((request.command, response.command),
        (READ_ATTRIBUTES, READ_ATTRIBUTES_RSP) | (WRITE_ATTRIBUTES, WRITE_ATTRIBUTES_RSP) |
        (CONFIGURE_REPORTING, CONFIGURE_REPORTING_RSP) | (READ_REPORTING, READ_REPORTING_RSP))
}

#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
struct CapturedZcl {
    group: bool,
    address: u16,
    endpoint: Option<u8>,
    cluster: u16,
    command: u8,
    manufacturer: Option<u16>,
    payload: Vec<u8>,
}

pub struct Hub {
    #[cfg(test)]
    captured_zcl: Mutex<Option<Vec<CapturedZcl>>>,
    stack: Arc<ZigbeeStack<RcpPhy, TokioRuntime>>,
    /// For raw frames and channel changes (Hue reset); normal traffic goes through the stack
    phy: Arc<RcpPhy>,
    ieee: Eui64,
    state_path: PathBuf,
    data: Mutex<Persisted>,
    save_lock: Mutex<()>,
    deferred_network_save: AtomicBool,
    dirty: Notify,
    reporting_write: tokio::sync::Mutex<()>,
    pending: Mutex<HashMap<PendingKey, PendingReply>>,
    seq: AtomicU8,
    events: broadcast::Sender<Event>,
    permit_until: Mutex<Option<Instant>>,
    interviews: Mutex<HashSet<String>>,
    tuya_announce_queries: Mutex<HashMap<String, (u16, Instant)>>,
    ikea_announces: Mutex<HashMap<String, (u16, Instant)>>,
    /// Values to write to sleepy devices when they wake: ieee → (feature → value)
    pending_writes: Mutex<HashMap<String, BTreeMap<String, Json>>>,
    /// Sleepy devices to re-interview when they wake
    wake_interviews: Mutex<HashSet<String>>,
    /// Devices being written to right now: one write at a time per device
    writing: Mutex<HashSet<String>>,
    tuya_writes: Mutex<()>,
    /// Sleepy devices whose writes are being attempted right now
    eager_writes: Mutex<HashSet<String>>,
    /// The last action frame per device (cluster, ZCL sequence), to drop repeats
    last_action_seq: Mutex<HashMap<String, (u8, u16, u8)>>,
    /// For radio properties the stack does not manage at runtime (TX power)
    /// The RCP firmware's version string
    ncp_version: Option<String>,
    started: Instant,
    serial_port: String,
    baudrate: u32,
    flow_control: crate::radio::Flow,
    logging: Arc<crate::logging::Logging>,
    /// Asks main to shut down; the service script starts zhub again
    restart: Notify,
    /// The MQTT bridge restarts when these change
    mqtt_settings: watch::Sender<store::MqttSettings>,
    /// The Matter bridge, likewise
    matter_settings: watch::Sender<store::MatterSettings>,
    matter_status: Mutex<Json>,
    matter_commands: mpsc::UnboundedSender<MatterCommand>,
    /// Taken by the Matter bridge when it starts
    matter_command_rx: Mutex<Option<mpsc::UnboundedReceiver<MatterCommand>>>,
    /// Devices last seen offline by the availability check
    offline: Mutex<HashSet<String>>,
    /// One network scan at a time: a second would only double the traffic
    scanning: tokio::sync::Mutex<()>,
    web_scan: Mutex<Option<WebScan>>,
    scene_lock: tokio::sync::Mutex<()>,
    ota: Mutex<Option<crate::ota::Active>>,
    ota_config: Mutex<crate::config::Ota>,
    config_path: PathBuf,
    startup_overrides: Vec<&'static str>,
    log_override: bool,
    default_log_filter: String,
    ota_control: Arc<tokio::sync::Mutex<()>>,
    ota_foreground: Mutex<Option<Instant>>,
    ota_wake_attempts: Mutex<HashMap<String, Instant>>,
    mqtt_status: Mutex<String>,
}

struct WebScan {
    id: u64,
    routes: bool,
    result: Option<Arc<crate::networkmap::NetworkMap>>,
}

/// Requests from the UI to the Matter bridge
#[derive(Debug)]
pub enum MatterCommand {
    /// Lets a controller add the bridge (another controller, or after losing the pairing)
    OpenCommissioning { reply: oneshot::Sender<Result<()>> },
    /// Forgets every controller: removes the fabrics and opens commissioning
    Reset,
}

/// What the settings page shows about the hub
#[derive(Debug, Serialize)]
pub struct HubInfo {
    pub version: &'static str,
    pub uptime_seconds: u64,
    pub radio_firmware: Option<String>,
    pub ieee: String,
    pub devices: usize,
    pub channel: u8,
    pub pan_id: u16,
    pub extended_pan_id: String,
    pub tx_power: i8,
    pub serial_port: String,
    pub baudrate: u32,
    pub flow_control: &'static str,
    /// Shown only when the page has a password
    #[serde(skip_serializing_if = "Option::is_none")]
    pub network_key: Option<String>,
    pub log_level: String,
    pub log_level_locked: bool,
    pub config_path: PathBuf,
    pub startup_overrides: Vec<&'static str>,
    pub settings: Json,
    pub ota: crate::config::Ota,
    pub mqtt_status: String,
    pub matter: Json,
}

/// Transmit power the RCP accepts (dBm)
const TX_POWER_RANGE: std::ops::RangeInclusive<i8> = -10..=20;

/// A binding with its destination's name (the hub or a known device)
#[derive(Debug, Serialize)]
pub struct BindingView {
    #[serde(flatten)]
    pub binding: zdo::Binding,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub dst_name: Option<String>,
}

fn no_reply_hint(e: anyhow::Error, what: &str) -> anyhow::Error {
    if e.is::<NoReply>() {
        anyhow!("the device did not answer, so it could not {what}. Battery devices: press its button and try again")
    } else {
        e
    }
}

/// The device did not answer a request in time
#[derive(Debug)]
struct NoReply;

impl std::fmt::Display for NoReply {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the device did not respond")
    }
}

impl std::error::Error for NoReply {}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// Drops the written value from the queue if it is still the queued one; a newer value
/// entered while the write was in flight stays and is written at the next wake-up
fn settle_pending(pending: &mut HashMap<String, BTreeMap<String, Json>>, ieee: &str, key: &str, written: &Json) {
    let Some(entries) = pending.get_mut(ieee) else {
        return;
    };
    if entries.get(key) == Some(written) {
        entries.remove(key);
    }
    if entries.is_empty() {
        pending.remove(ieee);
    }
}

/// No two devices share a name: the last four IEEE digits are appended if needed
fn unique_name(base: String, ieee: &str, taken: &[String]) -> String {
    let available = |name: &str| {
        let topic = crate::mqtt::topic_name(name);
        !taken.iter().any(|other| crate::mqtt::topic_name(other) == topic)
    };
    if available(&base) {
        return base;
    }
    let suffix = ieee.replace(':', "");
    let stem = format!("{base} {}", &suffix[suffix.len().saturating_sub(4)..]);
    if available(&stem) {
        return stem;
    }
    (2..).map(|n| format!("{stem} {n}")).find(|name| available(name)).unwrap()
}

/// Whether the user kept the automatic name: "Device xxxx" or a default an earlier
/// version assigned (the Turkish ones, or the model code)
fn untouched_name(device: &Device) -> bool {
    /// Automatic names of earlier, Turkish versions
    const LEGACY: &[&str] = &["Radyatör vanası", "Termostat"];
    let generated = Device::new(device.ieee.clone(), device.nwk).name;
    device.name == generated
        || device.name == generated.replacen("Device", "Cihaz", 1)
        || LEGACY.contains(&device.name.as_str())
        || device.model.as_deref() == Some(device.name.as_str())
}

/// Drops stale state keys the definition does not know (e.g. after the definition changed)
fn prune_state(device: &mut Device) {
    let features = devices::features(device);
    let has_color = crate::light_color::Capabilities::from_features(&features).enabled();
    device.state.retain(|key, _| {
        key == "update" || (has_color && key == "color") || features.iter().any(|f| f.key == key.as_str())
    });
}

/// Gives interviewed devices that still have an automatic name a name from their
/// definition or model; clears stale state keys
fn apply_default_names(data: &mut Persisted) {
    let ieees: Vec<String> = data.devices.keys().cloned().collect();
    for ieee in ieees {
        let taken: Vec<String> = data
            .devices
            .values()
            .filter(|d| d.ieee != ieee)
            .flat_map(|d| [d.name.clone(), d.ieee.clone()])
            .chain(data.groups.iter().map(|g| g.name.clone()))
            .collect();
        let Some(device) = data.devices.get_mut(&ieee) else {
            continue;
        };
        if !device.interviewed {
            continue;
        }
        prune_state(device);
        if untouched_name(device)
            && let Some(base) = devices::default_name(device)
        {
            device.name = unique_name(base, &device.ieee, &taken);
        }
    }
}

const FIRMWARE_REFRESH: &str = "@firmware-refresh";

fn invalidate_legacy_ota_firmware(device: &mut Device) -> Option<u32> {
    let version = device.ota_file_version?;
    let update = device.state.get("update")?;
    if update["state"] != "idle" || update["installed_version"] != version
        || update["latest_version"] != version || device.firmware_read_at_ota_version == Some(version)
    {
        return None;
    }
    device.firmware = None;
    Some(version)
}

fn has_firmware_version(records: &[zcl::AttributeRecord]) -> bool {
    records.iter().any(|record| {
        record.id == 0x4000 && record.value.as_ref().and_then(Value::as_str).is_some_and(|s| !s.is_empty())
    })
}

enum FeatureRead {
    Attributes { endpoint: u8, cluster: u16, manufacturer: Option<u16>, ids: [u16; 3], count: usize },
    TuyaQuery(u8),
    Cached,
}

fn feature_read_plan(device: &Device, key: &str) -> Result<FeatureRead> {
    let features = devices::feature_snapshot(device);
    let feature = features.iter().find(|f| f.key == key).with_context(|| format!("unknown feature: {key}"))?;
    match feature.source {
        Source::Attr { cluster, attr, manufacturer, ref conv, write, .. } if write != Write::ReportOnly => {
            let endpoint = feature.attribute_endpoint(device, cluster).context("the device does not have this attribute endpoint")?;
            let (ids, count) = match conv {
                devices::Conv::Meter { scale, .. } if scale.factor(device, endpoint, cluster).is_none()
                    && let Some(factors) = scale.attributes() => {
                    ([factors[0], factors[1], attr], 3)
                }
                _ => ([attr, 0, 0], 1),
            };
            Ok(FeatureRead::Attributes { endpoint, cluster, manufacturer, ids, count })
        }
        Source::Tuya { .. } if feature.access != devices::Access::Write => {
            if key == "on" && devices::catalog::tuya_state_report_only(device) {
                anyhow::ensure!(device.state.get(key).is_some_and(|value| !value.is_null()), "relay state has not been reported yet");
                return Ok(FeatureRead::Cached);
            }
            if !crate::mqtt::tuya_single_relay(device, feature) && device.state.get(key).is_some_and(|value| !value.is_null()) {
                return Ok(FeatureRead::Cached);
            }
            Ok(FeatureRead::TuyaQuery(tuya_endpoint(device).context("the device has no matching Tuya endpoint")?))
        }
        _ => bail!("{} cannot be read", feature.label),
    }
}

type AttributeAddress = (u8, u16, Option<u16>);
type AttributeReads = BTreeMap<AttributeAddress, Vec<u16>>;
type AttributeReports = BTreeMap<AttributeAddress, Vec<(String, ReportConfig)>>;

fn interview_factor_reads(device: &Device, features: &[Feature]) -> AttributeReads {
    let mut factor_reads = AttributeReads::new();
    for feature in features {
        let Source::Attr { cluster, manufacturer, conv: devices::Conv::Meter { scale, report_change: Some(_) }, .. } = feature.source else { continue; };
        if let (Some(endpoint), Some(attributes)) = (feature.attribute_endpoint(device, cluster), scale.attributes()) {
            let ids = factor_reads.entry((endpoint, cluster, manufacturer)).or_default();
            for attr in attributes {
                if !ids.contains(&attr) { ids.push(attr); }
            }
        }
    }
    factor_reads
}

fn interview_attributes(device: &Device, features: &[Feature], factor_reads: &AttributeReads) -> (AttributeReads, AttributeReports) {
    let mut reads = AttributeReads::new();
    let mut reports = AttributeReports::new();
    for feature in features {
        let Source::Attr {
            cluster,
            attr,
            ty,
            report,
            manufacturer,
            ref conv,
            write,
        } = feature.source
        else {
            continue;
        };
        if write == Write::ReportOnly {
            continue;
        }
        let Some(endpoint) = feature.attribute_endpoint(device, cluster) else { continue; };
        let attrs = reads.entry((endpoint, cluster, manufacturer)).or_default();
        if let devices::Conv::Meter { scale, .. } = conv
            && let Some(factors) = scale.attributes()
        {
            for factor in factors {
                if !attrs.contains(&factor) && !factor_reads.get(&(endpoint, cluster, manufacturer)).is_some_and(|ids| ids.contains(&factor)) {
                    attrs.insert(0, factor);
                }
            }
        }
        if !attrs.contains(&attr) {
            attrs.push(attr);
        }
        if let Some(report) = report
            && !reporting::uses_polling(device, cluster)
        {
            let saved = device.reporting.get(feature.key.as_str());
            // Apply vendor defaults only at commissioning. Re-interviews keep
            // explicit user overrides and the existing reporting configuration.
            let saved = saved.or_else(|| match device.model.as_deref() {
                Some("SNZB-02D" | "SNZB-02P" | "TRVZB" | "RDM001" | "RDM004" | "9290030171") =>
                    device.active_reporting.get(feature.key.as_str()),
                _ => None,
            });
            let report = reporting::commissioning_default(device, cluster, attr, report);
            let Some(change) = saved.map(|r| r.reportable_change).or_else(||
                devices::meter::report_change(device, endpoint, cluster, ty, conv, report.change)
            ) else { continue; };
            reports.entry((endpoint, cluster, manufacturer)).or_default().push((feature.key.to_string(), ReportConfig {
                attribute: attr,
                ty,
                min_interval: saved.map_or(report.min, |r| r.minimum_report_interval),
                max_interval: saved.map_or(report.max, |r| r.maximum_report_interval),
                reportable_change: change,
            }));
        }
    }

    if devices::card(device) == devices::Card::Light {
        for endpoint in device.endpoints.iter().filter(|ep| ep.in_clusters.contains(&cluster::COLOR)) {
            let attrs = reads.entry((endpoint.id, cluster::COLOR, None)).or_default();
            for attribute in [0x400a, 0x400b, 0x400c] {
                if !attrs.contains(&attribute) {
                    attrs.push(attribute);
                }
            }
        }
    }

    (reads, reports)
}

// The three-channel converter binds only endpoints 1 and 2. Two-channel
// variants also ship as DP-only devices, with no OnOff server to bind.
fn legacy_relay_binding(channels: usize, endpoint: u8, has_on_off: bool) -> bool {
    match channels {
        1 => endpoint == 1,
        2 => matches!(endpoint, 1 | 2) && has_on_off,
        3 => matches!(endpoint, 1 | 2),
        4 => (1..=4).contains(&endpoint),
        _ => false,
    }
}

// TS0726 combines an explicit pre-bind magic packet with tuyaBase's
// post-bind packet. The latter has exactly six attributes, no swBuildId.
fn scene_post_bind_read(device: &Device, features: &[Feature]) -> Option<(u8, &'static [u16])> {
    if devices::catalog::tuya_switch_channels(device) == 0 && (device.model.as_deref() != Some("TS0726") ||
        !features.iter().any(|f| matches!(&f.source, Source::RemoteOnOff(remote) if remote.tuya_scene()))) {
        return None;
    }
    device.endpoint_with(cluster::BASIC).map(|ep| (ep, &INTERVIEW_BASIC_ATTRIBUTES[..6]))
}

// Read the relay and startup memory before the second Basic request.
// Remove them from the later interview batch to avoid duplicate radio traffic.
fn take_tuya_startup_read(device: &Device, reads: &mut AttributeReads) -> Option<&'static [u16]> {
    const IDS: &[u16] = &[0, 0x8002];
    let batch = reads.get_mut(&(1, cluster::ON_OFF, None))?;
    if !batch.contains(&0x8002) || !devices::catalog::tuya_startup_read(device) { return None; }
    batch.retain(|attr| !IDS.contains(attr));
    Some(IDS)
}

fn extra_binding_targets<'a>(device: &'a Device, features: &'a [Feature]) -> impl Iterator<Item = (u8, u16)> + 'a {
    let remote = features.iter().filter_map(|feature| match &feature.source {
        Source::RemoteOnOff(remote) => Some(remote),
        _ => None,
    }).flat_map(|remote| remote.bindings(device).map(|ep| (ep, cluster::ON_OFF)));
    let extra_binds = devices::extra_binds(device);
    let relay = features.iter().any(|f| matches!(f.source, Source::Tuya { .. }))
        && devices::catalog::legacy_tuya(device) == Some(devices::catalog::LegacyTuya::Relay);
    let relay_binds = device.endpoints.iter().filter(move |ep| {
        relay && legacy_relay_binding(features.len(), ep.id, ep.in_clusters.contains(&cluster::ON_OFF))
    }).map(|ep| (ep.id, cluster::ON_OFF));
    let count = devices::catalog::tuya_switch_channels(device);
    let bind_count = if count == 1 && devices::catalog::tuya_startup_read(device) { 0 } else { count };
    let switches = (1..=bind_count)
        .filter(|&id| device.endpoints.iter().any(|ep| ep.id == id && ep.in_clusters.contains(&cluster::ON_OFF)))
        .map(|id| (id, cluster::ON_OFF));
    remote.chain(switches).chain(relay_binds).chain((0..extra_binds.len()).filter_map(move |index| {
        let cluster = extra_binds[index];
        device.endpoint_with_any(cluster).map(|endpoint| (endpoint, cluster))
    }))
}

/// Applies ZCL attribute records to the device state through its definition's features
fn apply_zcl_records(device: &mut Device, endpoint: Option<u8>, cluster_id: u16, manufacturer: Option<u16>, records: &[zcl::AttributeRecord]) {
    apply_zcl_records_from(device, endpoint, cluster_id, manufacturer, records, false);
}

const IAS_ENROLLMENT_ATTRIBUTES: &[u16] = &[0x0010, 0x0000];

fn ias_cie_write(coordinator: &[u8; 8]) -> Vec<u8> {
    zcl::write_attribute_payload(0x0010, types::EUI64, coordinator)
}

fn ias_enroll_frame(sequence: u8, zone: u8) -> Vec<u8> {
    zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE, sequence, 0,
        &[zcl::STATUS_SUCCESS, zone])
}

fn ias_enrolled_here(records: &[zcl::AttributeRecord], coordinator: &[u8; 8]) -> bool {
    let zone_state = records.iter().find(|record| record.id == 0x0000).and_then(|record| record.value.as_ref());
    let cie = records.iter().find(|record| record.id == 0x0010).and_then(|record| record.value.as_ref());
    zone_state.and_then(Value::as_i64) == Some(1)
        && matches!(cie, Some(Value::Bytes(address)) if address.as_slice() == coordinator)
}

/// Give an awake zone time to commit enrollment. A missing reply already
/// consumed the transport timeout, so don't keep probing a sleeping sensor.
async fn confirm_ias_enrollment<F: Future<Output = Result<bool>>>(mut read: impl FnMut() -> F) -> Result<bool> {
    const ATTEMPTS: usize = 3;
    const INTERVAL: Duration = Duration::from_millis(500);
    for _ in 0..ATTEMPTS {
        tokio::time::sleep(INTERVAL).await;
        if read().await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn enroll_ias_zone<Read, Write>(
    coordinator: &[u8; 8],
    mut read: impl FnMut() -> Read,
    write_cie: impl FnOnce() -> Write,
    send_response: impl FnOnce(),
) -> Result<bool>
where
    Read: Future<Output = Result<Vec<zcl::AttributeRecord>>>,
    Write: Future<Output = ()>,
{
    if read().await.is_ok_and(|records| ias_enrolled_here(&records, coordinator)) {
        return Ok(true);
    }
    write_cie().await;
    send_response();
    confirm_ias_enrollment(|| {
        let reply = read();
        async move { Ok(ias_enrolled_here(&reply.await?, coordinator)) }
    }).await
}

fn apply_ias_notification(device: &mut Device, endpoint: u8, payload: &[u8]) {
    let Some(bytes) = payload.get(..2) else { return; };
    let status = u16::from_le_bytes([bytes[0], bytes[1]]);
    let record = zcl::AttributeRecord {
        id: 0x0002,
        status: zcl::STATUS_SUCCESS,
        value: Some(Value::Uint(u64::from(status))),
    };
    apply_zcl_records_from(device, Some(endpoint), cluster::IAS_ZONE, None, &[record], true);
}

fn valve_reading(feature: &Feature, attribute: u16, raw: i64) -> Option<Json> {
    match attribute {
        0 | 0x12 if raw < -27315 => None,
        // ZCL RunningState: heat stages 1/2 are bits 0/3, cooling is 1/4.
        // Bit 15 occurs on devices reporting the vendor idle/heat variants.
        0x29 if feature.key == "heating" => {
            let heating = raw & 0x09 != 0;
            let fan = raw & 0x64;
            if raw & !0x806d != 0 || fan.count_ones() > 1 || (!heating && fan != 0) {
                return None;
            }
            Some(Json::Bool(heating))
        }
        _ => feature.decode_int(raw),
    }
}

fn apply_zcl_records_from(device: &mut Device, endpoint: Option<u8>, cluster_id: u16, manufacturer: Option<u16>,
    records: &[zcl::AttributeRecord], ias_notification: bool) {
    if cluster_id == cluster::BASIC {
        for record in records {
            let text = record.value.as_ref().and_then(Value::as_str).filter(|s| !s.is_empty());
            match record.id {
                0x0001 => device.application_version = record.value.as_ref().and_then(Value::as_i64).and_then(|v| v.try_into().ok()),
                0x0004 => device.manufacturer = text.map(str::to_owned),
                0x0005 => device.model = text.map(str::to_owned),
                0x4000 if manufacturer.is_none() => {
                    if let Some(version) = text {
                        device.firmware = Some(version.to_owned());
                        device.tuya_firmware_inferred = false;
                        device.firmware_read_at_ota_version = device.ota_file_version;
                    }
                }
                _ => {}
            }
        }
    }
    if cluster_id == 0xe000 && endpoint == Some(1) && manufacturer.is_none() {
        let channels = devices::catalog::inching_channels(device);
        for record in records.iter().filter(|r| r.id == 0xd003 && r.status == 0) {
            if let Some(state) = record.value.as_ref().and_then(Value::as_str)
                .and_then(|s| crate::tuya::inching_report(s, channels))
            {
                device.state.insert("inching_control_set".into(), state);
            }
        }
    }
    // If the model was just learned the definition may have changed: fetch features now
    let features = devices::feature_snapshot(device);
    if let Some(endpoint) = endpoint {
        for feature in features.iter().filter(|feature| feature.endpoint.is_none_or(|id| id == endpoint)) {
            let Source::Attr { cluster, conv: devices::Conv::Meter { scale, .. }, .. } = feature.source else { continue; };
            if cluster != cluster_id { continue; }
            if let Some(attributes) = scale.attributes() {
                for record in records.iter().filter(|record| attributes.contains(&record.id)) {
                    let key = devices::meter::factor_key(endpoint, cluster_id, record.id);
                    match record.value.as_ref().and_then(Value::as_i64).and_then(|v| u32::try_from(v).ok()) {
                        Some(value) => { device.metering_factors.insert(key, value); }
                        None => { device.metering_factors.remove(&key); }
                    }
                }
            }
        }
    }
    for feature in features.iter() {
        let Source::Attr {
            cluster,
            attr,
            conv,
            manufacturer: code,
            ty,
            ..
        } = feature.source.clone()
        else {
            continue;
        };
        if cluster_id == cluster::POWER_CONFIG && manufacturer.is_none()
            && matches!(conv, devices::Conv::IasNotificationBit { power_config_alarm: true, .. })
        {
            for record in records.iter().filter(|record| record.id == 0x003e) {
                if let Some(raw) = record.value.as_ref().and_then(Value::as_i64) {
                    // The four low-voltage alarm bits of each of the three battery banks.
                    device.state.insert(feature.key.to_string(), json!(raw & 0x00f0_3c0f != 0));
                }
            }
        }
        // A manufacturer-specific attribute id only means that attribute with the code
        if cluster != cluster_id || code.is_some_and(|code| manufacturer != Some(code))
            || feature.endpoint.is_some_and(|id| Some(id) != endpoint) {
            continue;
        }
        if matches!(conv, devices::Conv::IasNotificationBit { .. }) && !ias_notification {
            continue;
        }
        if cluster == cluster::COLOR && crate::light_color::is_color_internal(feature.key.as_str()) {
            continue;
        }
        let precision = match (device.model.as_deref(), feature.key.as_str()) {
            (Some("SNZB-02P" | "SNZB-02D"), "temperature") => device.options.get("temperature_precision"),
            (Some("SNZB-02P" | "SNZB-02D"), "humidity") => device.options.get("humidity_precision"),
            _ => None,
        }.and_then(Json::as_u64);
        let timer = matches!(feature.source, Source::Attr { write: Write::TuyaCountdown, .. });
        for record in records.iter().filter(|r| r.id == attr || timer && r.id == 0x4002) {
            let decoded = match &record.value {
                Some(Value::Str(text)) => conv.decode_text(text),
                Some(Value::Float(raw)) if ty == types::FLOAT32 => {
                    match conv {
                        devices::Conv::Number { divisor, .. } => {
                            let value = raw / divisor;
                            value.is_finite().then(|| json!(value))
                        }
                        _ => None,
                    }
                }
                _ if ty == types::FLOAT32 => None,
                Some(value) => value.as_i64().and_then(|raw| match conv {
                    devices::Conv::Meter { scale, .. } => scale.decode(device, endpoint?, cluster, raw).map(|value| json!(value)),
                    _ if cluster_id == cluster::COLOR && manufacturer.is_none()
                        && matches!(record.id, 7 | 0x400b | 0x400c)
                        && !crate::light_color::valid_reported_color_temp(raw) => None,
                    // A heating-only valve cannot report cooling or fan-only
                    // operation. Do not overwrite its previous state with idle.
                    _ if cluster_id == cluster::THERMOSTAT && manufacturer.is_none()
                        && device.model.as_deref() == Some("TRVZB") =>
                        valve_reading(feature, record.id, raw),
                    _ => feature.decode_int(raw),
                }),
                None => None,
            };
            if let Some(mut decoded) = decoded {
                if let Some(digits @ 0..=1) = precision
                    && let Some(value) = decoded.as_f64()
                {
                    // The measurements have two decimal places. Match Zigbee2MQTT's
                    // rounding, including negative values halfway between steps.
                    let factor = 10_f64.powi(digits as i32);
                    decoded = json!((value * factor + 0.5).floor() / factor);
                }
                device.state.insert(feature.key.to_string(), decoded);
            }
        }
    }
    if cluster_id == 0xfc03 && (features.iter().any(|feature| feature.key == "philips_raw")
        || devices::philips::has_effect(&features)
        || device.options.get("hue_native_control").and_then(Json::as_bool) == Some(true)) {
        for record in records.iter().filter(|record|record.id == 2) {
            if let Some(Value::Bytes(payload)) = &record.value
                && let Some(Json::Object(state)) = devices::philips::effect_report(cluster_id,manufacturer,payload)
            {
                device.state.extend(state);
            }
        }
    }
    if cluster_id == cluster::COLOR && manufacturer.is_none() {
        crate::light_color::apply_reports(device, &features, records);
    }
}

/// Applies Tuya datapoints to the device state; returns the ones the definition does not know
fn apply_tuya_frame<'a>(device: &mut Device, datapoints: &'a [tuya::Datapoint]) -> (Vec<&'a tuya::Datapoint>, Option<String>) {
    let mut action = None;
    let features = devices::features(device);
    let mut unknown = Vec::new();
    for dp in datapoints {
        let matching: Vec<_> = features.iter().filter(|f| f.matches_dp(dp.id)).collect();
        if matching.is_empty() {
            unknown.push(dp);
        }
        for feature in matching {
            let value = match feature.source {
                Source::Tuya { dp_type, conv: devices::Conv::Transform { .. }, .. } if dp_type != dp.ty => None,
                Source::Tuya { ref conv, .. } => match dp.as_int() {
                    Some(raw) => feature.decode_int(raw),
                    None => conv.decode_text(&String::from_utf8_lossy(&dp.data)),
                },
                Source::TuyaSchedule { divisor, .. } => Some(tuya::decode_schedule(&dp.data, divisor)),
                Source::Attr { .. } | Source::Command(_) | Source::Actions(_) | Source::RemoteOnOff(_) | Source::ThermostatSchedule => None,
            };
            if let Some(value) = value {
                if feature.key == "action" {
                    action = value.as_str().map(str::to_owned);
                }
                device.state.insert(feature.key.to_string(), value);
            }
        }
    }
    (unknown, action)
}

fn apply_tuya_report(device: &mut Device, command: u8, payload: &[u8]) -> Option<String> {
    let legacy = devices::catalog::legacy_tuya(device);
    if legacy.is_some() && !matches!(command, tuya::cmd::DATA_RESPONSE | tuya::cmd::DATA_REPORT)
        && !(legacy == Some(devices::catalog::LegacyTuya::Relay) && command == tuya::cmd::ACTIVE_STATUS_REPORT) {
        return None;
    }
    let mut datapoints = tuya::parse_datapoints(payload);
    if legacy.is_some() {
        datapoints.truncate(1);
    }
    let (unknown, action) = apply_tuya_frame(device, &datapoints);
    for dp in unknown {
        info!("{} Tuya DP {} (type {}): {:02x?}", device.ieee, dp.id, dp.ty, dp.data);
    }
    action
}

#[cfg(test)]
fn apply_tuya_datapoints<'a>(device: &mut Device, datapoints: &'a [tuya::Datapoint]) -> Vec<&'a tuya::Datapoint> {
    apply_tuya_frame(device, datapoints).0
}

/// Converts a feature value to a Tuya datapoint
fn tuya_datapoint(id: u8, dp_type: u8, raw: i64) -> Result<tuya::Datapoint> {
    Ok(match dp_type {
        tuya::dp_type::BOOL => tuya::Datapoint::bool(id, raw != 0),
        tuya::dp_type::ENUM => tuya::Datapoint::enumeration(id, u8::try_from(raw).context("option value does not fit")?),
        tuya::dp_type::VALUE => tuya::Datapoint::value(id, i32::try_from(raw).context("value does not fit")?),
        other => bail!("Tuya datapoint type {other} cannot be written"),
    })
}

fn tuya_feature_write(device: &Device, feature: &Feature, value: Json) -> Result<(tuya::Datapoint, Json)> {
    let Source::Tuya { dp, dp_type, .. } = feature.source else {
        bail!("{} is not a Tuya datapoint", feature.label);
    };
    let value = if value.as_str().is_some_and(|word| word.eq_ignore_ascii_case("TOGGLE"))
        && crate::mqtt::tuya_relay_toggle(device, feature)
    {
        let on = device.state.get(feature.key.as_str()).and_then(Json::as_bool)
            .with_context(|| format!("{} state is unknown. Set ON or OFF before toggling", feature.label))?;
        json!(!on)
    } else {
        value
    };
    let value = feature.validate(device, value)?;
    Ok((tuya_datapoint(dp, dp_type, feature.encode(&value)?)?, value))
}

// A missing rate and a Move command using the default rate have distinct MQTT representations.
fn decode_action(device: &Device, endpoint: u8, cluster: u16, header: &zcl::Header, payload: &[u8], group: Option<u16>) -> Option<(devices::Shared<str>, String, Option<u16>, Option<Option<u8>>)> {
    devices::features(device).into_iter().find_map(|feature| match feature.source {
        Source::Actions(actions) => actions.iter().find_map(|action| action.decode(cluster, header, payload))
            .map(|name| {
                let action_group = group.filter(|&id| id != 0 && matches!(cluster, cluster::ON_OFF | cluster::LEVEL));
                let rate = if cluster == cluster::LEVEL && matches!(header.command, 1 | 5) {
                    // 0xff requests the device default, represented as null by herdsman.
                    payload.get(1).map(|&rate| (rate != 0xff).then_some(rate))
                } else { None };
                (feature.key, name, action_group, rate)
            }),
        Source::RemoteOnOff(remote) => remote.decode(endpoint, cluster, header, payload)
            .map(|name| (feature.key, name, group.filter(|&id| id != 0 && !remote.tuya_scene()), None)),
        _ => None,
    })
}

fn countdown_command(device: &Device, feature: &Feature, value: &Json) -> Result<(u8, CommandFrame)> {
    let ep = feature.attribute_endpoint(device, cluster::ON_OFF).context("missing timer endpoint")?;
    let seconds = value.as_f64().filter(|v| v.fract() == 0.0 && (0.0..=43200.0).contains(v))
        .context("invalid countdown duration")? as u16;
    let [lo, hi] = seconds.to_le_bytes();
    Ok((ep, CommandFrame { cluster: cluster::ON_OFF, manufacturer: None, command: 0x42,
        payload: vec![0, lo, hi, lo, hi] }))
}

fn switch_command(device: &Device, feature: &Feature, value: Json) -> Result<(u8, CommandFrame, Option<Json>)> {
    let state = match value {
        Json::Object(message) => message,
        Json::Bool(on) => serde_json::Map::from_iter([("state".into(), json!(if on { "ON" } else { "OFF" }))]),
        value => serde_json::Map::from_iter([("state".into(), value)]),
    };
    let endpoint = feature.attribute_endpoint(device, cluster::ON_OFF).context("the device lacks the switch endpoint")?;
    let plan = crate::z2m_light::on_off(&state, &crate::z2m_light::Target {
        on: device.state.get(feature.key.as_str()).and_then(Json::as_bool),
        ..Default::default()
    })?;
    let Some(crate::z2m_light::Step::Command { cluster, command, payload }) = plan.steps.into_iter().next() else {
        bail!("empty relay command");
    };
    let state = plan.state.into_iter().next().map(|(_, value)| value);
    Ok((endpoint, CommandFrame { cluster, manufacturer: None, command, payload }, state))
}

fn attribute_write_frame(device: &Device, feature: &Feature, value: &Json) -> Result<(u8, CommandFrame)> {
    let Source::Attr { cluster, attr, ty, manufacturer, write: Write::Attribute, .. } = feature.source else {
        bail!("not a writable attribute");
    };
    let raw = match (&feature.kind, &feature.source, value.as_f64()) {
        (Kind::Numeric { step: None, .. }, Source::Attr { conv: devices::Conv::Number { divisor, .. }, .. }, Some(value)) => {
            (value * divisor).trunc() as i64
        }
        _ => feature.encode(value)?,
    };
    let bytes = zcl::encode_int(ty, raw).context("the value does not fit the attribute type")?;
    let ep = feature.attribute_endpoint(device, cluster).context("the device lacks the attribute endpoint")?;
    Ok((ep, CommandFrame {
        cluster, manufacturer, command: zcl::cmd::WRITE_ATTRIBUTES,
        payload: zcl::write_attribute_payload(attr, ty, &bytes),
    }))
}

fn tuya_version_endpoint(device: &Device) -> Option<u8> {
    if device.model.as_deref() == Some("TS0601") && (device.firmware.is_none() || device.tuya_firmware_inferred) {
        tuya_endpoint(device)
    } else {
        None
    }
}

fn tuya_needs_initial_state(device: &Device) -> bool {
    !device.interviewed || devices::feature_snapshot(device).iter().any(|feature| {
        matches!(feature.source, Source::Tuya { .. } | Source::TuyaSchedule { .. })
            && feature.key != "action"
            && device.state.get(feature.key.as_str()).is_none_or(Json::is_null)
    })
}

fn tuya_interview_commands(device: &Device) -> impl Iterator<Item = (u8, u8, &'static [u8])> {
    let commands = if devices::catalog::legacy_tuya(device).is_some() {
        [None, None]
    } else {
        [
            tuya_endpoint(device).filter(|_| tuya_needs_initial_state(device)).map(|ep| (ep, tuya::cmd::DATA_QUERY, &[][..])),
            tuya_version_endpoint(device).map(|ep| (ep, tuya::cmd::MCU_VERSION_REQUEST, &tuya::MCU_VERSION_REQUEST_BODY[..])),
        ]
    };
    commands.into_iter().flatten()
}

fn apply_tuya_firmware_response(device: &mut Device, endpoint: u8, payload: &[u8]) {
    if tuya_endpoint(device) == Some(endpoint) && (device.firmware.is_none() || device.tuya_firmware_inferred)
        && let Some(version) = device.application_version.and_then(|version| tuya::firmware_id(version, payload))
    {
        device.firmware = Some(version);
        device.tuya_firmware_inferred = true;
    }
}

fn tuya_endpoint(device: &Device) -> Option<u8> {
    match devices::catalog::tuya_endpoint(device) {
        Some(id) => device.endpoints.iter()
            .find(|ep| ep.id == id && ep.in_clusters.contains(&tuya::CLUSTER))
            .map(|ep| ep.id),
        None => device.endpoint_with(tuya::CLUSTER),
    }
}

/// The hub's Time cluster: a Read Attributes Response payload for the requested attributes
fn time_read_response(ids: &[u16], unix_now: u64, utc_offset: i64, base: TimeBase) -> Vec<u8> {
    let time = match base {
        TimeBase::Zigbee2000 => unix_now.saturating_sub(SECONDS_1970_TO_2000),
        TimeBase::Unix1970 => unix_now,
    } as i64;
    let mut out = Vec::new();
    for &id in ids {
        out.extend_from_slice(&id.to_le_bytes());
        let (ty, value): (u8, Vec<u8>) = match id {
            0x0000 => (types::UTC_TIME, (time as u32).to_le_bytes().to_vec()),
            // Bit 0: this device is the time master
            0x0001 => (types::BITMAP8, vec![0x01]),
            0x0002 => (types::INT32, (utc_offset as i32).to_le_bytes().to_vec()),
            0x0007 => (types::UINT32, ((time + utc_offset) as u32).to_le_bytes().to_vec()),
            _ => {
                out.push(0x86); // UNSUPPORTED_ATTRIBUTE
                continue;
            }
        };
        out.push(zcl::STATUS_SUCCESS);
        out.push(ty);
        out.extend(value);
    }
    out
}

async fn retry<T, F, Fut>(what: &str, mut attempt: F) -> Result<T>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T>>,
{
    let mut last_error = None;
    for n in 1..=3 {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(e) => {
                debug!("{what} attempt {n} failed: {e:#}");
                last_error = Some(e);
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("{what} failed")))
}

impl Hub {
    pub async fn start(
        opts: Options,
        mut data: Persisted,
        radio: crate::radio::Radio,
    ) -> Result<Arc<Self>> {
        let crate::radio::Radio { phy, ieee: radio_ieee } = radio;
        let spinel = phy.client();
        info!("Radio ready: {}", eui64_to_string(&radio_ieee));
        let ncp_version = match spinel.prop_value_get(ziggurat_spinel::SpinelPropertyId::NcpVersion).await {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes).trim_end_matches('\0').trim().to_owned();
                info!("Radio firmware: {text}");
                Some(text)
            }
            Err(e) => {
                warn!("cannot read the radio firmware version: {e:?}");
                None
            }
        };
        if !opts.log_override {
            let level = data.settings.log_level.as_deref().unwrap_or(&opts.default_log_filter);
            if opts.logging.level() != level && let Err(error) = opts.logging.set_level(level) {
                warn!("Saved log level not applied: {error:#}");
            }
        }
        if data.settings.matter.enabled {
            data.settings.matter.ensure_setup_code();
        }

        let mut network = match data.network.take() {
            Some(network) => network,
            None => {
                let network = store::new_network(&radio_ieee, opts.channel, opts.tx_power);
                info!(
                    "No saved network; forming a new one (channel {}, PAN 0x{:04x})",
                    network.channel, network.pan_id
                );
                network
            }
        };
        network::reserve_legacy_margin(&mut network);
        let ieee = parse_eui64(&network.ieee)?;
        let tx_power = network.tx_power;
        data.network = Some(network);
        let persisted = network::entries(&data)?;
        let stack = ZigbeeStack::restored(
            phy.clone(),
            persisted,
            // The hub handles coordinator ZCL and ZDO in its existing handlers.
            Application::default(),
            Tunables::default(),
            TokioSpawner::default(),
            Arc::new(AtomicU8::new(store::random_bytes::<1>()[0])),
            Arc::new(ziggurat_driver::sync::Mutex::new(tx_power)),
        ).context("missing Zigbee coordinator state")?;

        apply_default_names(&mut data);
        let recovered_ota = data.recover_interrupted_ota();
        let mqtt_settings = data.settings.mqtt.clone();
        let matter_settings = data.settings.matter.clone();
        let (matter_commands, matter_command_rx) = mpsc::unbounded_channel();
        // Resume pending requests and discover missing reporting configurations
        // on the next wake-up of already paired battery devices.
        let mut pending_writes: HashMap<_, _> = std::mem::take(&mut data.pending_writes).into_iter().collect();
        if !pending_writes.is_empty() {
            info!("{} device(s) have pending requests from before the restart", pending_writes.len());
        }
        let mut reporting_reads_added = false;
        for device in data.devices.values_mut() {
            reporting_reads_added |= reporting::queue_missing_reporting_reads(device, &mut pending_writes);
            if let Some(version) = invalidate_legacy_ota_firmware(device) {
                pending_writes.entry(device.ieee.clone()).or_default()
                    .insert(FIRMWARE_REFRESH.to_owned(), json!(version));
                reporting_reads_added = true;
            }
        }

        let (events, _) = broadcast::channel(256);
        let hub = Arc::new(Self {
            #[cfg(test)]
            captured_zcl: Mutex::new(None),
            stack,
            phy,
            ieee,
            state_path: opts.state_path,
            data: Mutex::new(data),
            save_lock: Mutex::new(()),
            deferred_network_save: AtomicBool::new(false),
            dirty: Notify::new(),
            reporting_write: tokio::sync::Mutex::new(()),
            pending: Mutex::new(HashMap::new()),
            seq: AtomicU8::new(store::random_bytes::<1>()[0]),
            events,
            permit_until: Mutex::new(None),
            interviews: Mutex::new(HashSet::new()),
            tuya_announce_queries: Mutex::new(HashMap::new()),
            ikea_announces: Mutex::new(HashMap::new()),
            pending_writes: Mutex::new(pending_writes),
            wake_interviews: Mutex::new(HashSet::new()),
            writing: Mutex::new(HashSet::new()),
            tuya_writes: Mutex::new(()),
            eager_writes: Mutex::new(HashSet::new()),
            last_action_seq: Mutex::new(HashMap::new()),
            ncp_version,
            started: Instant::now(),
            serial_port: opts.device,
            baudrate: opts.baudrate,
            flow_control: opts.flow_control,
            logging: opts.logging,
            restart: Notify::new(),
            mqtt_settings: watch::Sender::new(mqtt_settings),
            matter_settings: watch::Sender::new(matter_settings),
            matter_status: Mutex::new(json!({"supported": cfg!(feature = "matter"), "state": "disabled"})),
            matter_commands,
            matter_command_rx: Mutex::new(Some(matter_command_rx)),
            mqtt_status: Mutex::new("disabled".into()),
            ota: Mutex::new(None),
            ota_config: Mutex::new(opts.ota),
            config_path: opts.config_path,
            startup_overrides: opts.startup_overrides,
            log_override: opts.log_override,
            default_log_filter: opts.default_log_filter,
            ota_control: Arc::new(tokio::sync::Mutex::new(())),
            ota_foreground: Mutex::new(None),
            ota_wake_attempts: Mutex::new(HashMap::new()),
            offline: Mutex::new(HashSet::new()),
            scanning: tokio::sync::Mutex::new(()),
            web_scan: Mutex::new(None),
            scene_lock: tokio::sync::Mutex::new(()),
        });

        hub.save_now().await?;
        let handler = Arc::downgrade(&hub);
        hub.stack.spawn_notifier(move |notification| {
            if let Some(hub) = handler.upgrade() {
                hub.handle_notification(notification);
            }
        });
        hub.stack.spawn_nvram(network::Store::new(&hub), |_| {});
        let started = tokio::time::timeout(Duration::from_secs(30), hub.stack.start_network())
            .await.context("timed out starting the Zigbee network")
            .and_then(|result| result.map_err(|error| anyhow!("cannot start the network: {error}")));
        if let Err(error) = started {
            hub.stop_stack().await;
            return Err(error);
        }
        hub.stack.spawn_tracked(|stack| async move { stack.run().await; })?;
        if opts.sniff {
            // Disable the radio's filter so frames without a destination or for another PAN show too.
            if let Err(error) = hub.phy.client()
                .prop_value_set(ziggurat_spinel::SpinelPropertyId::MacPromiscuousMode, &[2])
                .await
            {
                hub.stop_stack().await;
                bail!("cannot enable promiscuous mode: {error:?}");
            }
            warn!("DIAGNOSTICS: radio in promiscuous mode, logging MAC command frames");
        }
        {
            let data = hub.data.lock().unwrap();
            let network = data.network.as_ref().unwrap();
            info!(
                "Network up: channel {}, PAN 0x{:04x}, {} devices",
                network.channel, network.pan_id, data.devices.len()
            );
        }
        tokio::spawn(hub.clone().saver());
        if reporting_reads_added || recovered_ota {
            hub.dirty.notify_one();
        }
        tokio::spawn(hub.clone().availability());
        tokio::spawn(hub.clone().poll_electrical_measurements());

        // Resume interviews the previous run left unfinished
        let unfinished: Vec<String> = hub
            .data
            .lock()
            .unwrap()
            .devices
            .values()
            .filter(|d| !d.interviewed)
            .map(|d| d.ieee.clone())
            .collect();
        for ieee in unfinished {
            hub.spawn_interview(ieee);
        }

        Ok(hub)
    }

    // ---- Hub settings ----

    pub fn info(&self) -> HubInfo {
        let data = self.data.lock().unwrap();
        let network = data.network.as_ref();
        HubInfo {
            version: env!("CARGO_PKG_VERSION"),
            uptime_seconds: self.uptime_seconds(),
            radio_firmware: self.ncp_version.clone(),
            ieee: eui64_to_string(&self.ieee),
            devices: data.devices.len(),
            channel: network.map_or(0, |n| n.channel),
            pan_id: network.map_or(0, |n| n.pan_id),
            extended_pan_id: network.map(|n| n.extended_pan_id.clone()).unwrap_or_default(),
            tx_power: network.map_or(0, |n| n.tx_power),
            // Only behind a password: with it the network can be joined or sniffed
            network_key: network.filter(|_| data.settings.ui_auth.is_some()).map(|n| n.network_key.clone()),
            serial_port: self.serial_port.clone(),
            baudrate: self.baudrate,
            flow_control: match self.flow_control {
                crate::radio::Flow::None => "None",
                crate::radio::Flow::Software => "Software (XON/XOFF)",
                crate::radio::Flow::Hardware => "Hardware (RTS/CTS)",
            },
            log_level: self.logging.level(),
            log_level_locked: self.log_override,
            config_path: self.config_path.clone(),
            startup_overrides: self.startup_overrides.clone(),
            settings: data.settings.public(),
            ota: self.ota_settings(),
            mqtt_status: self.mqtt_status.lock().unwrap().clone(),
            matter: self.matter_status.lock().unwrap().clone(),
        }
    }

    /// For the API (no MQTT password)
    pub fn public_settings(&self) -> Json {
        self.data.lock().unwrap().settings.public()
    }

    pub fn matter_settings(&self) -> watch::Receiver<store::MatterSettings> {
        self.matter_settings.subscribe()
    }

    pub fn set_matter_status(&self, status: impl Serialize) {
        if let Ok(value) = serde_json::to_value(status) {
            *self.matter_status.lock().unwrap() = value;
        }
    }

    pub fn take_matter_commands(&self) -> Option<mpsc::UnboundedReceiver<MatterCommand>> {
        self.matter_command_rx.lock().unwrap().take()
    }

    pub fn matter_command(&self, command: MatterCommand) -> Result<()> {
        if !cfg!(feature = "matter") {
            bail!("this build has no Matter support");
        }
        if !self.data.lock().unwrap().settings.matter.enabled {
            bail!("Matter is disabled");
        }
        self.matter_commands.send(command).map_err(|_| anyhow!("the Matter bridge is not running"))
    }

    pub async fn open_matter_commissioning(&self) -> Result<()> {
        let (reply, result) = oneshot::channel();
        self.matter_command(MatterCommand::OpenCommissioning { reply })?;
        tokio::time::timeout(Duration::from_secs(5), result)
            .await
            .context("the Matter bridge did not answer")?
            .context("the Matter bridge stopped before opening pairing")?
    }

    // ---- For the Matter bridge ----

    /// Sends a cluster-specific ZCL command to the device. Matter's On/Off, Level Control,
    /// Color Control and Identify commands are the ZCL ones, ids included.
    pub async fn send_zcl_command(&self, ieee: &str, cluster_id: u16, command: u8, payload: Vec<u8>) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        let (command, payload) = if cluster_id == cluster::COLOR && command == 0x0a
            && devices::catalog::ikea_via_color(&device)
        {
            (0x07, devices::ikea::convert_temperature_command(&payload)?)
        } else { (command, payload) };
        self.cluster_command(
            &device,
            CommandFrame {
                cluster: cluster_id,
                manufacturer: None,
                command,
                payload,
            },
        )
        .await
    }

    pub(crate) async fn send_group_member_color(
        &self, member: &store::GroupMember, command: u8, payload: Vec<u8>,
    ) -> Result<()> {
        let device = self.device(&member.ieee).context("group member not found")?;
        anyhow::ensure!(device.endpoints.iter().any(|endpoint| {
            endpoint.id == member.ep && endpoint.in_clusters.contains(&cluster::COLOR)
        }), "group member endpoint does not support color control");
        self.cluster_command_at(&device, member.ep, CommandFrame {
            cluster: cluster::COLOR, manufacturer: None, command, payload,
        }).await
    }

    pub(crate) async fn send_ikea_group_command(&self, id: u16, cluster: u16, command: u8, payload: &[u8]) -> Result<()> {
        let frame = zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE, self.next_seq(), command, payload);
        let handle = self.stack.send_aps_groupcast(id, HA_PROFILE, cluster, HUB_ENDPOINT, RADIUS, frame, TxPriority::UserNormal)
            .map_err(|error| anyhow!("cannot queue IKEA group command: {error:?}"))?;
        self.note_ota_foreground();
        handle.handed_off().await.map_err(|error| anyhow!("IKEA group command was not transmitted: {error:?}"))
    }

    /// Sends a cluster-specific ZCL command to a group (one multicast frame); the members
    /// that have the given features get `state` at once
    pub fn send_group_zcl(&self, id: u16, cluster_id: u16, command: u8, payload: &[u8], state: Vec<(&'static str, Json)>) -> Result<()> {
        let members = {
            let data = self.data.lock().unwrap();
            data.groups.iter().find(|g| g.id == id).context("group not found")?.members.clone()
        };
        let frame = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            command,
            payload,
        );
        #[cfg(test)]
        let captured = self.capture_zcl(true, id, None, cluster_id, &frame);
        #[cfg(not(test))]
        let captured = false;
        if !captured {
            self.stack
                .send_aps_groupcast(id, HA_PROFILE, cluster_id, HUB_ENDPOINT, RADIUS, frame, TxPriority::UserNormal)
                .map_err(|e| anyhow!("cannot send to the group: {e:?}"))?;
        }
        self.note_ota_foreground();
        for member in members {
            let Some(device) = self.device(&member.ieee) else {
                continue;
            };
            let features = devices::features(&device);
            let values: Vec<_> = state.iter().filter(|(k, _)| features.iter().any(|f| f.key == *k)).cloned().collect();
            if !values.is_empty() {
                self.set_state_values(&member.ieee, values);
            }
        }
        Ok(())
    }

    /// Sets state values ahead of the device's own report
    /// Reads attributes of a device; the answers update its state as reports do
    pub async fn read_attrs(&self, ieee: &str, cluster_id: u16, attrs: &[u16]) -> Result<()> {
        self.read_attrs_at(ieee, None, cluster_id, attrs).await
    }

    pub(crate) async fn read_attrs_at(&self, ieee: &str, endpoint: Option<u8>, cluster_id: u16, attrs: &[u16]) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        let ep = endpoint.or_else(|| device.endpoint_with(cluster_id)).context("the device does not have this cluster")?;
        self.read_attributes(device.nwk, ep, cluster_id, None, attrs).await.map(drop)
    }

    /// Reads a feature for MQTT `/get`. Tuya reports datapoints asynchronously.
    pub async fn read_feature(&self, ieee: &str, key: &str) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        match feature_read_plan(&device, key)? {
            FeatureRead::Attributes { endpoint, cluster, manufacturer, ids, count } => {
                self.read_attributes(device.nwk, endpoint, cluster, manufacturer, &ids[..count]).await.map(drop)
            }
            FeatureRead::TuyaQuery(endpoint) => self.queue_tuya_command(device.nwk, endpoint, tuya::cmd::DATA_QUERY, &[]),
            FeatureRead::Cached => Ok(()),
        }
    }

    /// Zigbee2MQTT's device options the hub takes; null removes one
    pub fn set_device_options(&self, ieee: &str, options: serde_json::Map<String, Json>) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        for (key, value) in &options {
            match key.as_str() {
                "transition" if value.is_null() => {}
                "transition" => {
                    value
                        .as_f64()
                        .filter(|t| t.is_finite() && (0.0..=6553.4).contains(t))
                        .context("transition: seconds, 0 to 6553.4")?;
                }
                "hue_native_control" if devices::philips::can_use_native_light(&device) => {
                    if !value.is_null() && !value.is_boolean() { bail!("hue_native_control: expected a boolean"); }
                }
                "effect_color_mode" if devices::philips::can_use_native_light(&device) => {
                    if !value.is_null() && !matches!(value.as_str(), Some("stop" | "update")) {
                        bail!("effect_color_mode: expected stop or update");
                    }
                }
                "unfreeze_support" if devices::catalog::supports_ikea_unfreeze(&device) => {
                    if !value.is_null() && !value.is_boolean() {
                        bail!("unfreeze_support: expected a boolean");
                    }
                }
                "temperature_precision" | "humidity_precision"
                    if matches!(device.model.as_deref(), Some("SNZB-02P" | "SNZB-02D")) => {
                    if !value.is_null() && !matches!(value.as_u64(), Some(0..=3)) {
                        bail!("{key}: expected an integer from 0 to 3");
                    }
                }
                "measurement_poll_interval" if reporting::polling_profile(&device) => {
                    if !value.is_null() && !matches!(value.as_i64(), Some(-1 | 1..=65535)) {
                        bail!("measurement_poll_interval: -1 to disable, or 1 to 65535 seconds");
                    }
                }
                _ => bail!("unknown option: {key}"),
            }
        }
        self.update_device(ieee, |d| {
            for (key, value) in options {
                if value.is_null() {
                    d.options.remove(&key);
                } else {
                    d.options.insert(key, value);
                }
            }
        });
        Ok(())
    }

    /// Sets state values without telling anyone yet (a `republish` follows)
    pub fn set_state_quiet(&self, ieee: &str, values: Vec<(&'static str, Json)>) {
        let mut data = self.data.lock().unwrap();
        if let Some(device) = data.devices.get_mut(ieee) {
            let mut mode = None;
            let mut temp = None;
            let mut color = serde_json::Map::new();
            for (key,value) in values {
                match key {
                    "color_mode" => mode = Some(value),
                    "color_temp" => temp = Some(value),
                    "color" => if let Json::Object(fields) = value { color = fields; },
                    _ => { device.state.insert(key.to_owned(),value); }
                }
            }
            if mode.is_some() || !color.is_empty() {
                crate::light_color::update(device,mode,temp,color);
            } else if let Some(temp) = temp { device.state.insert("color_temp".into(),temp); }
            drop(data);
            self.dirty.notify_one();
        }
    }

    pub fn set_state_values(&self, ieee: &str, values: Vec<(&'static str, Json)>) {
        self.update_device(ieee, |d| {
            for (key, value) in values {
                d.state.insert(key.to_owned(), value);
            }
        });
    }

    pub fn device_view(&self, ieee: &str) -> Option<DeviceView> {
        let data = self.data.lock().unwrap();
        data.devices.get(ieee).map(|d| self.view(d, &data.settings))
    }

    /// The device's Matter endpoint: allocated once, from 2 up, never reused
    pub fn matter_endpoint(&self, ieee: &str) -> u16 {
        let mut data = self.data.lock().unwrap();
        if let Some(&id) = data.matter_endpoints.get(ieee) {
            return id;
        }
        let id = data.matter_endpoints.values().max().map_or(2, |max| max + 1);
        data.matter_endpoints.insert(ieee.to_owned(), id);
        drop(data);
        self.dirty.notify_one();
        id
    }

    /// Tells everyone when a device goes offline or comes back: being offline is no
    /// message for a while, which no message announces
    async fn availability(self: Arc<Self>) {
        loop {
            tokio::time::sleep(AVAILABILITY_CHECK).await;
            let now_offline: HashSet<String> = {
                let data = self.data.lock().unwrap();
                data.devices.values().filter(|d| offline(&data.settings, d)).map(|d| d.ieee.clone()).collect()
            };
            let changed: Vec<String> = {
                let mut offline = self.offline.lock().unwrap();
                let changed = offline.symmetric_difference(&now_offline).cloned().collect();
                *offline = now_offline;
                changed
            };
            for ieee in changed {
                let Some(view) = self.device_view(&ieee) else {
                    continue;
                };
                info!("{} is {}", view.device.name, if view.offline { "offline" } else { "online again" });
                let _ = self.events.send(Event::Device { device: view });
            }
        }
    }

    /// Where the hub keeps its files (the state file's directory)
    pub fn data_dir(&self) -> PathBuf {
        self.state_path.parent().filter(|dir| !dir.as_os_str().is_empty())
            .map_or_else(|| PathBuf::from("."), PathBuf::from)
    }

    pub fn mqtt_settings(&self) -> watch::Receiver<store::MqttSettings> {
        self.mqtt_settings.subscribe()
    }

    pub fn set_mqtt_status(&self, status: impl Into<String>) {
        *self.mqtt_status.lock().unwrap() = status.into();
    }

    pub fn hub_ieee(&self) -> String {
        eui64_to_string(&self.ieee)
    }

    /// The web UI's password check, if one is set
    pub fn ui_auth(&self) -> Option<store::UiAuth> {
        self.data.lock().unwrap().settings.ui_auth.clone()
    }

    /// Sets (or with `None` removes) the web UI password; returns the new cookie key
    pub fn set_ui_password(&self, password: Option<&str>) -> Result<Option<String>> {
        let auth = match password {
            Some(p) if p.chars().count() < 4 => bail!("the password must be at least 4 characters"),
            Some(p) => Some(store::UiAuth::new(p)),
            None => None,
        };
        let key = auth.as_ref().map(|a| a.key.clone());
        // Commit before acknowledging a credential change. Serialize with the saver.
        let _guard = self.save_lock.lock().unwrap();
        let mut next = self.snapshot();
        next.settings.ui_auth = auth.clone();
        next.save(&self.state_path)?;
        self.data.lock().unwrap().settings.ui_auth = auth;
        info!("Web UI password updated");
        let _ = self.events.send(Event::Settings);
        Ok(key)
    }

    fn ota_settings(&self) -> crate::config::Ota {
        *self.ota_config.lock().unwrap()
    }

    /// Validate and save the patch before changing live settings.
    pub fn patch_settings(&self, mut patch: Json) -> Result<()> {
        let object = patch.as_object_mut().context("settings must be an object")?;
        if self.log_override && object.contains_key("log_level") {
            bail!("the log level is controlled by RUST_LOG or --log-level");
        }
        let ota_patch = object.remove("ota");
        anyhow::ensure!(object.keys().all(|key| matches!(key.as_str(),
            "availability_mains_minutes" | "availability_battery_minutes" | "permit_join_seconds" |
            "log_level" | "mqtt" | "matter")), "unknown or read-only setting");
        let change_preferences = !object.is_empty();
        let mut data = self.data.lock().unwrap();
        let current = &data.settings;
        let mut merged = serde_json::to_value(current)?;
        merge_json(&mut merged, patch);
        let mut settings: store::Settings = serde_json::from_value(merged).context("invalid settings")?;
        settings.validate()?;
        settings.matter.passcode = current.matter.passcode;
        settings.matter.discriminator = current.matter.discriminator;
        settings.ui_auth.clone_from(&current.ui_auth);
        if settings.matter.enabled {
            settings.matter.ensure_setup_code();
        }
        if settings.mqtt.password.as_deref().is_none_or(str::is_empty) {
            settings.mqtt.password.clone_from(&current.mqtt.password);
        }
        let level_changed = settings.log_level != current.log_level;
        let level = settings.log_level.as_deref().unwrap_or(&self.default_log_filter);
        if level_changed {
            tracing_subscriber::EnvFilter::try_new(level).context("invalid log level")?;
        }
        let ota = ota_patch.map(|patch| -> Result<_> {
            anyhow::ensure!(patch.is_object(), "OTA settings must be an object");
            let mut merged = serde_json::to_value(self.ota_settings())?;
            merge_json(&mut merged, patch);
            serde_json::from_value::<crate::config::Ota>(merged)?.checked()
        }).transpose()?;
        if ota.is_some() || change_preferences {
            crate::config::FileConfig::save(&self.config_path, change_preferences.then_some(&settings), ota)?;
        }
        if level_changed {
            self.logging.set_level(level)?;
        }
        if let Some(ota) = ota {
            *self.ota_config.lock().unwrap() = ota;
        }
        self.matter_settings.send_if_modified(|current| {
            let changed = *current != settings.matter;
            *current = settings.matter.clone();
            changed
        });
        self.mqtt_settings.send_if_modified(|current| {
            let changed = *current != settings.mqtt;
            *current = settings.mqtt.clone();
            changed
        });
        data.settings = settings;
        drop(data);
        self.dirty.notify_one();
        let _ = self.events.send(Event::Settings);
        Ok(())
    }

    /// Changes the radio's transmit power now and keeps it for the next start. The
    /// stack's own copy (used if the radio resets) changes only with a restart.
    pub async fn set_tx_power(&self, dbm: i8) -> Result<i8> {
        if !TX_POWER_RANGE.contains(&dbm) {
            bail!("transmit power must be {}..{} dBm", TX_POWER_RANGE.start(), TX_POWER_RANGE.end());
        }
        self.phy.client()
            .prop_value_set(ziggurat_spinel::SpinelPropertyId::PhyTxPower, &[dbm as u8])
            .await
            .map_err(|e| anyhow!("the radio refused the transmit power: {e:?}"))?;
        // The radio may round to a level it supports
        let actual = match self.phy.client().prop_value_get(ziggurat_spinel::SpinelPropertyId::PhyTxPower).await {
            Ok(bytes) => bytes.first().map_or(dbm, |&b| b as i8),
            Err(_) => dbm,
        };
        info!("Transmit power: {actual} dBm");
        if let Some(network) = self.data.lock().unwrap().network.as_mut() {
            network.tx_power = actual;
        }
        self.dirty.notify_one();
        Ok(actual)
    }

    pub fn request_restart(&self, source: &str) {
        info!("Restart requested via {source}");
        self.restart.notify_one();
    }

    pub async fn restart_requested(&self) {
        self.restart.notified().await;
    }

    pub fn network_health(&self) -> Json {
        let (radio_timeouts, elapsed) = self.phy.client().command_timeouts();
        let last_radio_timeout = elapsed.and_then(|elapsed| {
            SystemTime::now().checked_sub(elapsed)?.duration_since(UNIX_EPOCH).ok().map(|time| time.as_secs())
        });
        let data = self.data.lock().unwrap();
        let offline_devices = data.devices.values().filter(|device| offline(&data.settings, device)).count();
        json!({
            "radio_timeouts": radio_timeouts,
            "last_radio_timeout": last_radio_timeout,
            "offline_devices": offline_devices,
            "total_devices": data.devices.len(),
        })
    }

    pub fn uptime_seconds(&self) -> u64 {
        self.started.elapsed().as_secs()
    }

    pub fn mqtt_device_health(&self) -> Json {
        let data = self.data.lock().unwrap();
        let devices = data.devices.values().map(|device| {
            let stats = &device.health;
            let rate = stats.first_message
                .map(|first| first.elapsed().as_secs_f64())
                .filter(|&seconds| seconds > 0.0)
                .map_or(0.0, |seconds| (stats.messages as f64 / seconds * 10_000.0).round() / 10_000.0);
            (crate::networkmap::eui64_hex(&device.ieee), json!({
                "messages": stats.messages,
                "messages_per_sec": rate,
                "leave_count": stats.leave_count,
                "network_address_changes": stats.network_address_changes,
            }))
        }).collect::<serde_json::Map<String, Json>>();
        Json::Object(devices)
    }

    pub fn log_lines(&self, after: u64) -> Vec<crate::logging::Line> {
        self.logging.buffer.since(after, 500)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    pub(crate) fn catalog_devices(&self) -> Vec<Device> {
        self.data.lock().unwrap().devices.values().map(|device| {
            let mut identity = Device::new(device.ieee.clone(), device.nwk);
            identity.model.clone_from(&device.model);
            identity.manufacturer.clone_from(&device.manufacturer);
            identity
        }).collect()
    }

    pub fn devices(&self) -> Vec<DeviceView> {
        let data = self.data.lock().unwrap();
        data.devices.values().map(|d| self.view(d, &data.settings)).collect()
    }

    pub fn data_directory(&self) -> &std::path::Path {
        self.state_path.parent().filter(|path| !path.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."))
    }

    fn view(&self, device: &Device, settings: &store::Settings) -> DeviceView {
        let features = devices::feature_snapshot(device);
        let mut pending = Vec::new();
        let mut pending_reporting_reads = Vec::new();
        let reporting_fields = {
            let queue = self.pending_writes.lock().unwrap();
            let entries = queue.get(&device.ieee);
            if let Some(entries) = entries {
                for key in entries.keys() {
                    if let Some(attribute) = key.strip_prefix(reporting::REPORTING_READ_PREFIX) {
                        pending_reporting_reads.push(attribute.to_owned());
                    } else {
                        pending.push(key.clone());
                    }
                }
            }
            reporting::reporting_fields(device, &features, entries)
        };
        DeviceView {
            offline: offline(settings, device),
            card: devices::card(device),
            definition: devices::definition_info(device),
            features,
            interviewing: self.interviews.lock().unwrap().contains(&device.ieee),
            ota_supported: devices::catalog::allows_ota(device) && device.endpoints.iter().any(|endpoint|endpoint.out_clusters.contains(&cluster::OTA)),
            waiting_for_wake: self.wake_interviews.lock().unwrap().contains(&device.ieee),
            pending,
            pending_reporting_reads,
            reporting_fields,
            measurement_poll_interval: reporting::measurement_poll_setting(device),
            device: device.clone(),
        }
    }

    fn device(&self, ieee: &str) -> Option<Device> {
        self.data.lock().unwrap().devices.get(ieee).cloned()
    }

    fn ieee_for_nwk(&self, nwk: u16) -> Option<String> {
        let data = self.data.lock().unwrap();
        data.devices
            .values()
            .find(|d| d.nwk == nwk)
            .map(|d| d.ieee.clone())
    }

    fn is_sleepy(&self, nwk: u16) -> bool {
        let data = self.data.lock().unwrap();
        data.devices
            .values()
            .find(|d| d.nwk == nwk)
            .is_some_and(|d| !d.rx_on_when_idle)
    }

    /// Changes a device; if anything changed, publishes it and schedules a save
    fn update_device(&self, ieee: &str, change: impl FnOnce(&mut Device)) {
        let view = {
            let mut guard = self.data.lock().unwrap();
            let data = &mut *guard;
            let Some(device) = data.devices.get_mut(ieee) else {
                return;
            };
            let before = serde_json::to_value(&*device).ok();
            change(device);
            if serde_json::to_value(&*device).ok() == before {
                return;
            }
            self.view(device, &data.settings)
        };
        let _ = self.events.send(Event::Device { device: view });
        self.dirty.notify_one();
    }

    /// Publishes a device's state again although it did not change: Zigbee2MQTT answers
    /// every command this way, which corrects a client that lost track
    pub fn republish(&self, ieee: &str) {
        self.emit_device(ieee);
    }

    fn emit_device(&self, ieee: &str) {
        if let Some(device) = self.device_view(ieee) {
            let _ = self.events.send(Event::Device { device });
        }
    }

    fn next_seq(&self) -> u8 {
        self.seq.fetch_add(1, Ordering::Relaxed)
    }

    // ---- Incoming traffic ----

    fn handle_notification(self: &Arc<Self>, notification: ZigbeeNotification) {
        match notification {
            ZigbeeNotification::ReceivedApsCommand {
                source,
                destination,
                group,
                profile_id,
                cluster_id,
                src_ep,
                dst_ep,
                lqi,
                rssi,
                data,
                ..
            } => {
                self.touch(source.0, lqi, rssi);
                if cluster_id != cluster::OTA && let Some(ieee) = self.ieee_for_nwk(source.0) {
                    self.ota_wake(&ieee, None);
                }
                self.flush_pending_writes(source.0);
                self.start_wake_interview(source.0);
                if profile_id == ZDO_PROFILE {
                    self.handle_zdo(source.0, destination.0, cluster_id, &data);
                } else {
                    self.handle_zcl(source.0, src_ep, dst_ep, cluster_id, &data, group);
                }
            }
            ZigbeeNotification::DeviceJoined {
                nwk,
                ieee,
                device_type,
                rx_on_when_idle,
                ..
            } => {
                let router = matches!(device_type, Some(NwkDeviceType::Router));
                self.device_joined(eui64_to_string(&ieee), nwk.0, rx_on_when_idle, router);
            }
            ZigbeeNotification::DeviceLeft { nwk, ieee, reason } => {
                let ieee = ieee.map_or_else(|| self.ieee_for_nwk(nwk.0), |e| Some(eui64_to_string(&e)));
                info!("Device left: {ieee:?} ({reason:?})");
                if let Some(ieee) = &ieee
                    && matches!(reason, DeviceLeaveReason::Announced { .. })
                    && let Some(device) = self.data.lock().unwrap().devices.get_mut(ieee)
                {
                    device.health.leave_count += 1;
                }
                // Forget a device that left without announcing a rejoin; sleepy children
                // that timed out rejoin by themselves
                if let (Some(ieee), DeviceLeaveReason::Announced { rejoin: false }) = (ieee, reason) {
                    self.forget(&ieee);
                }
            }
            ZigbeeNotification::ApsDecryptionFailure { source_ieee, .. } => {
                warn!(
                    "cannot decrypt an APS frame from {}; the device may need to be paired again",
                    eui64_to_string(&source_ieee)
                );
            }
            // Persistence is handled by the NVRAM adapter. Green Power device
            // commissioning and decoding are outside the hub's APS event path.
            ZigbeeNotification::FrameCounterUpdate { .. }
            | ZigbeeNotification::ApsFrameCounterUpdate { .. }
            | ZigbeeNotification::LinkKeyUpdate { .. }
            | ZigbeeNotification::LinkKeyRemoved { .. }
            | ZigbeeNotification::ChannelChanged { .. }
            | ZigbeeNotification::UpdateIdChanged { .. }
            | ZigbeeNotification::NetworkManagerChanged { .. }
            | ZigbeeNotification::ChannelMaskChanged { .. }
            | ZigbeeNotification::NwkAddressChanged { .. }
            | ZigbeeNotification::PanIdChanged { .. }
            | ZigbeeNotification::NetworkKeyChanged { .. }
            | ZigbeeNotification::DepthChanged { .. }
            | ZigbeeNotification::ChildChanged { .. }
            | ZigbeeNotification::ChildRemoved { .. }
            | ZigbeeNotification::RouteRecord { .. }
            | ZigbeeNotification::RouteRecordRemoved { .. }
            | ZigbeeNotification::ReceivedGpdf { .. } => {}
        }
    }

    fn touch(&self, nwk: u16, lqi: u8, rssi: i8) {
        let mut data = self.data.lock().unwrap();
        if let Some(device) = data.devices.values_mut().find(|d| d.nwk == nwk) {
            device.last_seen = Some(now_unix());
            device.lqi = Some(lqi);
            device.rssi = Some(rssi);
            device.health.first_message.get_or_insert_with(Instant::now);
            device.health.messages += 1;
        }
    }

    fn device_joined(self: &Arc<Self>, ieee: String, nwk: u16, rx_on_when_idle: bool, router: bool) {
        let (needs_interview, changed) = {
            let mut data = self.data.lock().unwrap();
            let is_new = !data.devices.contains_key(&ieee);
            let device = data
                .devices
                .entry(ieee.clone())
                .or_insert_with(|| Device::new(ieee.clone(), nwk));
            let address_changed = device.nwk != nwk;
            if address_changed {
                device.health.network_address_changes += 1;
            }
            let changed = is_new || address_changed;
            device.nwk = nwk;
            device.rx_on_when_idle = rx_on_when_idle;
            device.router |= router;
            device.last_seen = Some(now_unix());
            (!device.interviewed, changed)
        };
        // The join, Update-Device and Device_annce may report the same event three times
        if changed {
            info!("Device joined: {ieee} (nwk 0x{nwk:04x})");
        }
        self.emit_device(&ieee);
        self.dirty.notify_one();
        if needs_interview {
            self.spawn_interview(ieee);
        }
    }

    fn complete(&self, key: PendingKey, payload: Vec<u8>) {
        if let Some(waiter) = self.pending.lock().unwrap().remove(&key) {
            let _ = waiter.sender.send(payload);
        }
    }

    fn complete_zcl(&self, nwk: u16, ep: u8, cluster: u16, header: zcl::Header, body: &[u8], data: &[u8]) {
        let key = PendingKey::Zcl { nwk, ep, cluster, seq: header.seq };
        let mut pending = self.pending.lock().unwrap();
        if let std::collections::hash_map::Entry::Occupied(entry) = pending.entry(key)
            && entry.get().request.is_some_and(|request| answers_zcl(request, header, body))
        {
            let _ = entry.remove().sender.send(data.to_vec());
        }
    }

    fn handle_zdo(self: &Arc<Self>, source: u16, destination: u16, cluster_id: u16, data: &[u8]) {
        let Some((&tsn, payload)) = data.split_first() else {
            return;
        };
        if cluster_id & zdo::cluster::RESPONSE != 0 {
            self.complete(
                PendingKey::Zdo {
                    cluster: cluster_id,
                    tsn,
                },
                payload.to_vec(),
            );
            return;
        }

        let to_us = destination == 0x0000;
        let reply = match cluster_id {
            zdo::cluster::DEVICE_ANNCE => {
                if let Ok((nwk, ieee, capability)) = zdo::parse_device_annce(payload) {
                    let ieee = eui64_to_string(&Eui64(ieee));
                    self.device_joined(
                        ieee.clone(),
                        nwk,
                        zdo::annce_rx_on_when_idle(capability),
                        capability & 0x02 != 0,
                    );
                    self.query_tuya_on_announce(&ieee);
                    self.restore_ikea_on_announce(&ieee);
                }
                None
            }
            zdo::cluster::NODE_DESC_REQ if to_us => {
                (zdo::parse_nwk_of_interest(payload) == Some(0x0000)).then(|| zdo::our_node_desc_rsp(0x0000))
            }
            zdo::cluster::ACTIVE_EP_REQ if to_us => Some(zdo::our_active_ep_rsp(0x0000, HUB_ENDPOINT)),
            zdo::cluster::SIMPLE_DESC_REQ if to_us => {
                (payload.get(2) == Some(&HUB_ENDPOINT)).then(|| zdo::our_simple_desc_rsp(0x0000, HUB_ENDPOINT))
            }
            zdo::cluster::MATCH_DESC_REQ => {
                // IAS sensors look for the hub with this; without an answer they never enroll
                matches!(
                    zdo::parse_nwk_of_interest(payload),
                    Some(0x0000 | 0xFFFC | 0xFFFD | 0xFFFF)
                )
                .then(|| zdo::our_match_desc_rsp(0x0000, HUB_ENDPOINT))
            }
            zdo::cluster::IEEE_ADDR_REQ => (zdo::parse_nwk_of_interest(payload) == Some(0x0000))
                .then(|| zdo::our_addr_rsp(self.ieee.0, 0x0000)),
            zdo::cluster::NWK_ADDR_REQ => (zdo::parse_nwk_addr_req_ieee(payload) == Some(self.ieee.0))
                .then(|| zdo::our_addr_rsp(self.ieee.0, 0x0000)),
            _ => None,
        };

        if let Some(body) = reply {
            let mut frame = vec![tsn];
            frame.extend(body);
            if let Err(e) = self.send(
                source,
                ZDO_PROFILE,
                cluster_id | zdo::cluster::RESPONSE,
                0,
                0,
                frame,
                false,
            ) {
                debug!("cannot send ZDO response: {e:#}");
            }
        }
    }

    fn handle_zcl(self: &Arc<Self>, source: u16, src_ep: u8, dst_ep: u8, cluster_id: u16, data: &[u8], group: Option<u16>) {
        let Some((header, payload)) = zcl::Header::parse(data) else {
            return;
        };
        let ieee = self.ieee_for_nwk(source);
        if cluster_id != cluster::OTA {
            self.note_ota_foreground();
        }

        if !header.cluster_specific() {
            match header.command {
                // The device reads from the hub: only the Time cluster is served
                zcl::cmd::READ_ATTRIBUTES if !header.server_to_client() => {
                    if cluster_id == cluster::TIME {
                        self.answer_time_read(source, src_ep, dst_ep, &header, payload, ieee.as_deref());
                    }
                    return;
                }
                zcl::cmd::REPORT_ATTRIBUTES => {
                    if let Some(ieee) = &ieee {
                        self.apply_records(ieee, src_ep, cluster_id, header.manufacturer, &zcl::parse_report(payload));
                    }
                    self.default_response(source, src_ep, cluster_id, &header, ieee.as_deref());
                }
                zcl::cmd::READ_ATTRIBUTES_RSP => {
                    if let Some(ieee) = &ieee {
                        self.apply_records(ieee, src_ep, cluster_id, header.manufacturer, &zcl::parse_read_response(payload));
                    }
                }
                _ => {}
            }
            if header.command != zcl::cmd::REPORT_ATTRIBUTES && dst_ep == HUB_ENDPOINT {
                self.complete_zcl(source, src_ep, cluster_id, header, payload, data);
            }
            return;
        }

        if cluster_id == cluster::OTA && !header.server_to_client() && header.manufacturer.is_none()
            && dst_ep == HUB_ENDPOINT
        {
            if let Some(ieee) = self.ota_source(source) {
                self.handle_ota(&ieee, source, src_ep, &header, payload);
            }
            return;
        }

        // A cluster-specific response (e.g. Add Group Response) answers a request of ours;
        // a frame nobody waits for passes through unchanged
        if header.server_to_client() && dst_ep == HUB_ENDPOINT {
            self.complete_zcl(source, src_ep, cluster_id, header, payload, data);
        }

        if cluster_id == cluster::THERMOSTAT
            && header.server_to_client()
            && header.command == crate::thermostat::GET_WEEKLY_SCHEDULE_RSP
        {
            // TRVZB refuses Get Weekly Schedule (0x81), but a device may still send these
            if let (Some(ieee), Some((days, day))) = (&ieee, crate::thermostat::parse_get_rsp(payload)) {
                self.update_device(ieee, |d| {
                    let merged = crate::thermostat::merge(d.state.get("weekly_schedule"), &days, &day);
                    d.state.insert("weekly_schedule".into(), merged);
                });
            }
            return;
        }

        if cluster_id == cluster::IAS_ZONE && header.server_to_client() {
            match header.command {
                // Zone Status Change Notification
                0x00 => {
                    if let Some(ieee) = &ieee && payload.len() >= 2 {
                        self.update_device(ieee, |d| apply_ias_notification(d, src_ep, payload));
                    }
                    self.default_response(source, src_ep, cluster_id, &header, ieee.as_deref());
                }
                // Zone Enroll Request
                0x01 => {
                    if let (Some(ieee), Some(bytes)) = (&ieee, payload.get(..2)) {
                        let zone_type = u16::from_le_bytes([bytes[0], bytes[1]]);
                        self.update_device(ieee, |d| {
                            d.state.insert("zone_type".into(), json!(zone_type));
                        });
                    }
                    self.send_enroll_response(source, src_ep, Some(header.seq));
                }
                _ => {}
            }
            return;
        }

        if cluster_id == cluster::POLL_CONTROL && header.server_to_client() && header.command == 0x00 {
            // Check-in: with a write pending, ask for fast polling so the write gets through
            let has_pending = ieee
                .as_ref()
                .is_some_and(|ieee| self.pending_writes.lock().unwrap().contains_key(ieee));
            let mut body = vec![u8::from(has_pending)];
            body.extend_from_slice(&FAST_POLL_QUARTER_SECONDS.to_le_bytes());
            let frame = zcl::frame(
                zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE,
                header.seq,
                0x00,
                &body,
            );
            if let Err(e) = self.send(source, HA_PROFILE, cluster::POLL_CONTROL, HUB_ENDPOINT, src_ep, frame, false) {
                debug!("cannot send check-in response: {e:#}");
            }
            return;
        }

        if cluster_id == tuya::CLUSTER && header.server_to_client() {
            self.handle_tuya(source, src_ep, ieee.as_deref(), &header, payload);
            return;
        }

        if let Some(ieee) = &ieee
            && self.handle_action(ieee, src_ep, cluster_id, &header, payload, group)
        {
            if group.is_none() { self.default_response(source, src_ep, cluster_id, &header, Some(ieee)); }
            return;
        }

        debug!(
            "Unhandled ZCL command: nwk 0x{source:04x} cluster 0x{cluster_id:04x} command 0x{:02x}",
            header.command
        );
    }

    /// A command the device sent (a button press): becomes the value of its action
    /// feature. Returns whether a definition knew the command.
    fn handle_action(&self, ieee: &str, endpoint: u8, cluster_id: u16, header: &zcl::Header, payload: &[u8], group: Option<u16>) -> bool {
        let Some(device) = self.device(ieee) else {
            return false;
        };
        let Some((key, name, action_group, action_rate)) = decode_action(&device, endpoint, cluster_id, header, payload, group) else {
            return false;
        };
        // Repeat suppression is endpoint-local, as separate buttons can use the same sequence.
        let repeat = self.last_action_seq.lock().unwrap().insert(ieee.to_owned(), (endpoint, cluster_id, header.seq))
            == Some((endpoint, cluster_id, header.seq));
        if !repeat {
            info!("{ieee} {key} = {name}");
            self.update_device(ieee, |d| {
                d.state.insert(key.to_string(), json!(name));
            });
            // Every press, also one that repeats the last value (the state then does not
            // change and no device event goes out)
            let _ = self.events.send(Event::Action {
                ieee: ieee.to_owned(),
                name: device.name.clone(),
                key: key.to_string(),
                action: name,
                action_group,
                action_rate,
            });
        }
        true
    }

    fn answer_time_read(&self, nwk: u16, src_ep: u8, dst_ep: u8, header: &zcl::Header, payload: &[u8], ieee: Option<&str>) {
        let ids: Vec<u16> = payload.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        let base = ieee
            .and_then(|ieee| self.device(ieee))
            .map_or(TimeBase::Zigbee2000, |d| devices::time_base(&d));
        let body = time_read_response(&ids, now_unix(), tuya::utc_offset_seconds(), base);
        let frame = zcl::frame(
            zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            header.seq,
            zcl::cmd::READ_ATTRIBUTES_RSP,
            &body,
        );
        debug!("Answered time read: nwk 0x{nwk:04x} {ids:04x?} ({base:?})");
        let src = if dst_ep == 0 { HUB_ENDPOINT } else { dst_ep };
        if let Err(e) = self.send(nwk, HA_PROFILE, cluster::TIME, src, src_ep, frame, false) {
            debug!("cannot send time response: {e:#}");
        }
    }

    fn restore_ikea_on_announce(self: &Arc<Self>, ieee: &str) {
        let Some(device) = self.device(ieee) else { return };
        if !device.interviewed || !devices::catalog::ikea_restore_on_announce(&device) {
            return;
        }
        let mut announces = self.ikea_announces.lock().unwrap();
        let now = Instant::now();
        if announces.get(ieee).is_some_and(|&(nwk, last)| nwk == device.nwk && now.duration_since(last) < Duration::from_secs(3)) {
            return;
        }
        announces.insert(ieee.to_owned(), (device.nwk, now));
        drop(announces);
        let hub = self.clone();
        tokio::spawn(async move {
            hub.restore_ikea_reporting(&device).await;
            for (key, value) in devices::ikea::restore_settings(&device) {
                if let Err(error) = hub.set(&device.ieee, key, value).await {
                    debug!("{} could not restore IKEA setting {key}: {error:#}", device.ieee);
                }
            }
        });
    }

    fn query_tuya_on_announce(&self, ieee: &str) {
        let Some(device) = self.device(ieee) else { return };
        // An initial interview already queries the Tuya endpoint.
        if !device.interviewed || !devices::catalog::query_on_announce(&device) {
            return;
        }
        let Some(ep) = tuya_endpoint(&device) else { return };
        let mut queries = self.tuya_announce_queries.lock().unwrap();
        let now = Instant::now();
        if queries.get(ieee).is_some_and(|&(nwk, sent)| {
            nwk == device.nwk && now.duration_since(sent) < TUYA_ANNOUNCE_DEBOUNCE
        }) {
            return;
        }
        match self.queue_tuya_command(device.nwk, ep, tuya::cmd::DATA_QUERY, &[]) {
            Ok(()) => {
                queries.insert(ieee.to_owned(), (device.nwk, now));
                debug!("{ieee} Tuya datapoint query queued on device announce");
            }
            Err(error) => warn!("{ieee} cannot query Tuya datapoints on device announce: {error:#}"),
        }
    }

    fn handle_tuya(&self, nwk: u16, ep: u8, ieee: Option<&str>, header: &zcl::Header, payload: &[u8]) {
        match header.command {
            command if tuya::cmd::carries_datapoints(command) => {
                let Some(ieee) = ieee else {
                    return;
                };
                let mut action = None;
                self.update_device(ieee, |device| {
                    if devices::catalog::tuya_endpoint(device).is_some_and(|id| id != ep) {
                        return;
                    }
                    action = apply_tuya_report(device, command, payload).map(|value| (device.name.clone(), value));
                });
                if let Some((name, action)) = action
                    && self.last_action_seq.lock().unwrap().insert(ieee.to_owned(), (ep, tuya::CLUSTER, header.seq))
                        != Some((ep, tuya::CLUSTER, header.seq))
                {
                    let _ = self.events.send(Event::Action {
                        ieee:ieee.to_owned(), name, key:"action".into(), action, action_group:None, action_rate:None,
                    });
                }
            }
            tuya::cmd::MCU_VERSION_RESPONSE => {
                if let Some(ieee) = ieee {
                    self.update_device(ieee, |device| apply_tuya_firmware_response(device, ep, payload));
                }
            }
            tuya::cmd::MCU_SYNC_TIME => {
                let since_2000 = ieee
                    .and_then(|ieee| self.device(ieee))
                    .and_then(|d| devices::definition(&d))
                    .is_none_or(|def| def.tuya_time_since_2000);
                let body = tuya::time_sync_payload(now_unix(), tuya::utc_offset_seconds(), since_2000);
                self.send_tuya(nwk, ep, tuya::cmd::MCU_SYNC_TIME, &body);
            }
            tuya::cmd::GATEWAY_CONNECTION_STATUS => {
                // The gateway is online: some devices only report after hearing this
                self.send_tuya(nwk, ep, tuya::cmd::GATEWAY_CONNECTION_STATUS, &[0x01, 0x00, 0x01]);
            }
            _ => {}
        }
        self.default_response(nwk, ep, tuya::CLUSTER, header, ieee);
    }

    fn send_tuya(&self, nwk: u16, ep: u8, command: u8, body: &[u8]) {
        if let Err(e) = self.queue_tuya_command(nwk, ep, command, body) {
            warn!("cannot send Tuya command 0x{command:02x}: {e:#}");
        }
    }

    fn queue_tuya_command(&self, nwk: u16, ep: u8, command: u8, body: &[u8]) -> Result<()> {
        let frame = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            command,
            body,
        );
        #[cfg(test)]
        if self.capture_zcl(false, nwk, Some(ep), tuya::CLUSTER, &frame) {
            return Ok(());
        }
        self.send(nwk, HA_PROFILE, tuya::CLUSTER, HUB_ENDPOINT, ep, frame, true)
    }

    fn apply_records(&self, ieee: &str, endpoint: u8, cluster_id: u16, manufacturer: Option<u16>, records: &[zcl::AttributeRecord]) {
        self.update_device(ieee, |device| apply_zcl_records(device, Some(endpoint), cluster_id, manufacturer, records));
    }

    fn default_response(&self, nwk: u16, ep: u8, cluster_id: u16, header: &zcl::Header, ieee: Option<&str>) {
        if header.disable_default_response() || header.manufacturer.is_some() {
            return;
        }
        if ieee.is_some_and(|ieee| {
            self.data.lock().unwrap().devices.get(ieee).is_some_and(devices::catalog::skip_default_response)
        }) { return; }
        let direction = if header.server_to_client() {
            0
        } else {
            zcl::FC_SERVER_TO_CLIENT
        };
        let frame = zcl::frame(
            zcl::FC_DISABLE_DEFAULT_RESPONSE | direction,
            header.seq,
            zcl::cmd::DEFAULT_RSP,
            &[header.command, zcl::STATUS_SUCCESS],
        );
        if let Err(e) = self.send(nwk, HA_PROFILE, cluster_id, HUB_ENDPOINT, ep, frame, false) {
            debug!("cannot send Default Response: {e:#}");
        }
    }

    fn send_enroll_response(&self, nwk: u16, ep: u8, sequence: Option<u8>) {
        // The zone ID only has meaning within this hub
        let zone_id = (nwk & 0x7F) as u8;
        let frame = ias_enroll_frame(sequence.unwrap_or_else(|| self.next_seq()), zone_id);
        if let Err(e) = self.send(nwk, HA_PROFILE, cluster::IAS_ZONE, HUB_ENDPOINT, ep, frame, true) {
            warn!("cannot send IAS enroll response: {e:#}");
        }
    }

    // ---- Outgoing requests ----

    #[allow(clippy::too_many_arguments)]
    fn send(
        &self,
        nwk: u16,
        profile: u16,
        cluster_id: u16,
        src_ep: u8,
        dst_ep: u8,
        data: Vec<u8>,
        aps_ack: bool,
    ) -> Result<()> {
        self.send_with_priority(nwk, profile, cluster_id, src_ep, dst_ep, data, aps_ack, TxPriority::UserNormal)
    }

    fn note_ota_foreground(&self) {
        *self.ota_foreground.lock().unwrap() = Some(Instant::now());
    }

    #[allow(clippy::too_many_arguments)]
    fn send_with_priority(
        &self,
        nwk: u16,
        profile: u16,
        cluster_id: u16,
        src_ep: u8,
        dst_ep: u8,
        data: Vec<u8>,
        aps_ack: bool,
        priority: TxPriority,
    ) -> Result<()> {
        let sleepy = self.is_sleepy(nwk);
        self.stack
            .send_aps_unicast(
                Nwk(nwk),
                profile,
                cluster_id,
                src_ep,
                dst_ep,
                if aps_ack { ApsAck::Request } else { ApsAck::None },
                None, // allocate a fresh APS counter
                RADIUS,
                data,
                None,
                sleepy,
                priority,
                RouteDirective::StackDecides,
            )
            .map_err(|e| anyhow!("cannot queue the send: {e:?}"))?;
        if cluster_id != cluster::OTA {
            self.note_ota_foreground();
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn request(
        &self,
        key: PendingKey,
        nwk: u16,
        profile: u16,
        cluster_id: u16,
        src_ep: u8,
        dst_ep: u8,
        data: Vec<u8>,
        wait: Option<Duration>,
    ) -> Result<Vec<u8>> {
        let (tx, rx) = oneshot::channel();
        {
            let mut pending = self.pending.lock().unwrap();
            if pending.get(&key).is_some_and(|waiter| !waiter.sender.is_closed()) {
                if matches!(key, PendingKey::OtaVersion { .. }) {
                    bail!("A firmware version read is already in progress");
                }
                bail!("Zigbee request sequence already in use");
            }
            let request = if matches!(key, PendingKey::Zcl { .. }) {
                Some(zcl::Header::parse(&data).context("invalid outgoing ZCL header")?.0)
            } else { None };
            pending.insert(key, PendingReply { sender: tx, request });
        }
        if let Err(e) = self.send(nwk, profile, cluster_id, src_ep, dst_ep, data, true) {
            self.pending.lock().unwrap().remove(&key);
            return Err(e);
        }
        let wait = wait.unwrap_or(if self.is_sleepy(nwk) {
            SLEEPY_REPLY_TIMEOUT
        } else {
            REPLY_TIMEOUT
        });
        match tokio::time::timeout(wait, rx).await {
            Ok(Ok(response)) => Ok(response),
            _ => {
                self.pending.lock().unwrap().remove(&key);
                Err(NoReply.into())
            }
        }
    }

    async fn zdo_request(&self, nwk: u16, cluster_id: u16, payload: Vec<u8>) -> Result<Vec<u8>> {
        self.zdo_request_within(nwk, cluster_id, payload, None).await
    }

    /// `wait` overrides the reply timeout
    async fn zdo_request_within(&self, nwk: u16, cluster_id: u16, payload: Vec<u8>, wait: Option<Duration>) -> Result<Vec<u8>> {
        let tsn = self.next_seq();
        let mut data = vec![tsn];
        data.extend(payload);
        let key = PendingKey::Zdo {
            cluster: cluster_id | zdo::cluster::RESPONSE,
            tsn,
        };
        self.request(key, nwk, ZDO_PROFILE, cluster_id, 0, 0, data, wait)
            .await
    }

    async fn zcl_request(
        &self,
        nwk: u16,
        ep: u8,
        cluster_id: u16,
        frame_control: u8,
        command: u8,
        payload: &[u8],
    ) -> Result<(zcl::Header, Vec<u8>)> {
        self.zcl_request_with(nwk, ep, cluster_id, frame_control, None, command, payload)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn zcl_request_with(
        &self,
        nwk: u16,
        ep: u8,
        cluster_id: u16,
        frame_control: u8,
        manufacturer: Option<u16>,
        command: u8,
        payload: &[u8],
    ) -> Result<(zcl::Header, Vec<u8>)> {
        self.zcl_request_within(nwk, ep, cluster_id, frame_control, manufacturer, command, payload, None)
            .await
    }

    /// `wait` overrides the reply timeout
    #[allow(clippy::too_many_arguments)]
    async fn zcl_request_within(
        &self,
        nwk: u16,
        ep: u8,
        cluster_id: u16,
        frame_control: u8,
        manufacturer: Option<u16>,
        command: u8,
        payload: &[u8],
        wait: Option<Duration>,
    ) -> Result<(zcl::Header, Vec<u8>)> {
        let seq = self.next_seq();
        let frame = zcl::manufacturer_frame(frame_control, manufacturer, seq, command, payload);
        #[cfg(test)]
        if self.capture_zcl(false, nwk, Some(ep), cluster_id, &frame) {
            let reply = match (frame_control & zcl::FC_CLUSTER_SPECIFIC, command) {
                (0, zcl::cmd::WRITE_ATTRIBUTES) =>
                    zcl::frame(zcl::FC_SERVER_TO_CLIENT, seq, zcl::cmd::WRITE_ATTRIBUTES_RSP, &[0]),
                (0, zcl::cmd::CONFIGURE_REPORTING) =>
                    zcl::frame(zcl::FC_SERVER_TO_CLIENT, seq, zcl::cmd::CONFIGURE_REPORTING_RSP, &[0]),
                _ => zcl::frame(zcl::FC_SERVER_TO_CLIENT, seq, zcl::cmd::DEFAULT_RSP, &[command, 0]),
            };
            let (header, body) = zcl::Header::parse(&reply).unwrap();
            return Ok((header, body.to_vec()));
        }
        let key = PendingKey::Zcl { nwk, seq, ep, cluster: cluster_id };
        let response = self
            .request(key, nwk, HA_PROFILE, cluster_id, HUB_ENDPOINT, ep, frame, wait)
            .await?;
        let (header, body) =
            zcl::Header::parse(&response).ok_or_else(|| anyhow!("malformed ZCL response"))?;
        Ok((header, body.to_vec()))
    }

    #[cfg(test)]
    fn capture_zcl(&self, group: bool, address: u16, endpoint: Option<u8>, cluster: u16, frame: &[u8]) -> bool {
        let mut capture = self.captured_zcl.lock().unwrap();
        if let Some(frames) = capture.as_mut() {
            let (header, payload) = zcl::Header::parse(frame).unwrap();
            frames.push(CapturedZcl { group, address, endpoint, cluster, command: header.command,
                manufacturer: header.manufacturer, payload: payload.to_vec() });
            true
        } else {
            false
        }
    }

    async fn read_attributes(
        &self,
        nwk: u16,
        ep: u8,
        cluster_id: u16,
        manufacturer: Option<u16>,
        ids: &[u16],
    ) -> Result<Vec<zcl::AttributeRecord>> {
        let (header, body) = self
            .zcl_request_with(
                nwk,
                ep,
                cluster_id,
                0x00,
                manufacturer,
                zcl::cmd::READ_ATTRIBUTES,
                &zcl::read_attributes_payload(ids),
            )
            .await?;
        if header.command != zcl::cmd::READ_ATTRIBUTES_RSP {
            bail!("attribute read rejected (command 0x{:02x})", header.command);
        }
        Ok(zcl::parse_read_response(&body))
    }

    /// Some devices omit the software build from the multi-attribute interview read.
    async fn read_interview_firmware(&self, device: &Device) -> Result<()> {
        if let Some(ep) = device.endpoint_with(cluster::BASIC)
            && let Ok(records) = self.read_attributes(device.nwk, ep, cluster::BASIC, None, &[0x4000]).await
            && has_firmware_version(&records)
        {
            return Ok(());
        }

        let Some(ep) = device.endpoints.iter().find(|ep| ep.out_clusters.contains(&cluster::OTA)) else {
            return Ok(());
        };
        let notify = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            0x00, // Image Notify with only a query jitter, set to 100%
            &[0x00, 100],
        );
        self.request(
            PendingKey::OtaVersion { ieee: parse_eui64(&device.ieee)?.0, ep: ep.id },
            device.nwk,
            ep.profile,
            cluster::OTA,
            HUB_ENDPOINT,
            ep.id,
            notify,
            None,
        ).await?;
        Ok(())
    }

    // ---- Interview ----

    /// A short delay after joining so the device finishes the key exchange
    pub fn spawn_interview(self: &Arc<Self>, ieee: String) {
        self.spawn_interview_after(ieee, Duration::from_secs(2));
    }

    /// A sleepy device just sent something: interview it right away while it is awake
    fn start_wake_interview(self: &Arc<Self>, nwk: u16) {
        let Some(ieee) = self.ieee_for_nwk(nwk) else {
            return;
        };
        if self.wake_interviews.lock().unwrap().remove(&ieee) {
            info!("{ieee} woke up, interviewing");
            self.spawn_interview_after(ieee, Duration::ZERO);
        }
    }

    fn spawn_interview_after(self: &Arc<Self>, ieee: String, delay: Duration) {
        if !self.interviews.lock().unwrap().insert(ieee.clone()) {
            return;
        }
        self.emit_device(&ieee);
        let hub = self.clone();
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            let result = hub.interview(&ieee).await;
            hub.interviews.lock().unwrap().remove(&ieee);
            match result {
                Ok(()) => info!("{ieee} interviewed"),
                Err(e) => warn!("{ieee} interview failed: {e:#}"),
            }
            hub.emit_device(&ieee);
        });
    }

    async fn interview(self: &Arc<Self>, ieee: &str) -> Result<()> {
        let nwk = self.device(ieee).context("device not in the list")?.nwk;
        info!("{ieee} interviewing");

        let desc = retry("Node_Desc", || async move {
            let rsp = self
                .zdo_request(nwk, zdo::cluster::NODE_DESC_REQ, zdo::node_desc_req(nwk))
                .await?;
            zdo::parse_node_desc_rsp(&rsp)
        })
        .await?;
        self.update_device(ieee, |d| {
            d.router = desc.logical_type == 1;
            d.rx_on_when_idle = desc.rx_on_when_idle();
        });

        let endpoint_ids = retry("Active_EP", || async move {
            let rsp = self
                .zdo_request(nwk, zdo::cluster::ACTIVE_EP_REQ, zdo::active_ep_req(nwk))
                .await?;
            zdo::parse_active_ep_rsp(&rsp)
        })
        .await?;

        let mut endpoints = Vec::new();
        for ep in endpoint_ids {
            if ep == GREEN_POWER_ENDPOINT {
                continue;
            }
            let endpoint = retry("Simple_Desc", || async move {
                let rsp = self
                    .zdo_request(nwk, zdo::cluster::SIMPLE_DESC_REQ, zdo::simple_desc_req(nwk, ep))
                    .await?;
                zdo::parse_simple_desc_rsp(&rsp)
            })
            .await?;
            if endpoint.profile != GREEN_POWER_PROFILE {
                endpoints.push(endpoint);
            }
        }
        self.update_device(ieee, |d| d.endpoints = endpoints);

        let device = self.device(ieee).context("device not in the list")?;
        let mut firmware_read = false;
        if let Some(ep) = device.endpoint_with(cluster::BASIC) {
            // Tuya devices do not send data until these are read in a single request;
            // harmless for other devices
            match self
                .read_attributes(nwk, ep, cluster::BASIC, None, INTERVIEW_BASIC_ATTRIBUTES)
                .await
            {
                Ok(records) => firmware_read = has_firmware_version(&records),
                Err(e) => warn!("{ieee} cannot read basic info: {e:#}"),
            }
        }

        if !firmware_read && let Err(e) = self.read_interview_firmware(&device).await {
            debug!("{ieee} cannot read firmware version: {e:#}");
        }
        self.configure(ieee).await;

        if let Some(device) = self.device(ieee) {
            for (endpoint, command, body) in tuya_interview_commands(&device) {
                self.send_tuya(nwk, endpoint, command, body);
            }
        }

        let taken: Vec<String> = {
            let data = self.data.lock().unwrap();
            data.devices
                .values()
                .filter(|d| d.ieee != ieee)
                .flat_map(|d| [d.name.clone(), d.ieee.clone()])
                .chain(data.groups.iter().map(|g| g.name.clone()))
                .collect()
        };
        self.update_device(ieee, |d| {
            d.interviewed = true;
            d.unavailable_reporting.clear();
            prune_state(d);
            if untouched_name(d) && let Some(base) = devices::default_name(d) {
                d.name = unique_name(base, &d.ieee, &taken);
            }
        });
        let reporting_reads_added = self.device(ieee).is_some_and(|device| {
            reporting::queue_missing_reporting_reads(&device, &mut self.pending_writes.lock().unwrap())
        });
        if reporting_reads_added {
            self.dirty.notify_one();
            self.emit_device(ieee);
        }
        Ok(())
    }

    /// Derived from the device's features: binds the reported clusters to the hub,
    /// configures reporting, enrolls the IAS zone and reads every readable attribute.
    /// Individual failures do not stop the interview: some devices skip some steps.
    async fn configure(self: &Arc<Self>, ieee: &str) {
        let _guard = self.reporting_write.lock().await;
        let Some(device) = self.device(ieee) else {
            return;
        };
        let Ok(device_ieee) = parse_eui64(ieee) else {
            return;
        };
        let nwk = device.nwk;
        let features = devices::features(&device);

        // Manufacturer-specific attributes go in requests of their own
        let factor_reads = interview_factor_reads(&device, &features);
        let mut device = device;
        for (&(ep, cluster_id, manufacturer), ids) in &factor_reads {
            // A failed scale read must not reuse cached factors after a device reset.
            for &attr in ids {
                device.metering_factors.remove(&devices::meter::factor_key(ep, cluster_id, attr));
            }
            if let Ok(records) = self.read_attributes(nwk, ep, cluster_id, manufacturer, ids).await {
                apply_zcl_records(&mut device, Some(ep), cluster_id, manufacturer, &records);
            }
        }
        let (mut reads, reports) = interview_attributes(&device, &features, &factor_reads);

        let mut bound = HashSet::new();
        for (&(ep, cluster_id, manufacturer), entries) in &reports {
            if !device.interviewed {
                let ids: Vec<_> = entries.iter()
                    .filter(|(key, _)| !device.initial_reporting.contains_key(key.as_str()))
                    .map(|(_, config)| config.attribute)
                    .collect();
                for chunk in ids.chunks(READ_CHUNK) {
                    match self.read_initial_reporting(&device, ep, cluster_id, manufacturer, chunk).await {
                        Ok(responses) => self.update_device(ieee, |d| {
                            for response in responses {
                                if let Some((key, _)) = entries.iter().find(|(_, config)| config.attribute == response.attribute)
                                    && let Some(config) = reporting::ReportingIntervals::from_response(&response)
                                {
                                    d.initial_reporting.entry((*key).to_owned()).or_insert(config);
                                    d.active_reporting.insert((*key).to_owned(), config);
                                }
                            }
                        }),
                        Err(e) => {
                            debug!("{ieee} cluster 0x{cluster_id:04x} initial reporting unavailable: {e:#}");
                            break;
                        }
                    }
                }
            }
            if bound.insert((ep, cluster_id)) {
                self.bind(ieee, nwk, device_ieee, ep, cluster_id).await;
            }
            let configs: Vec<_> = entries.iter().map(|(_, config)| *config).collect();
            match self
                .zcl_request_with(
                    nwk,
                    ep,
                    cluster_id,
                    0x00,
                    manufacturer,
                    zcl::cmd::CONFIGURE_REPORTING,
                    &zcl::configure_reporting_payload(&configs),
                )
                .await
            {
                Ok((header, body))
                    if header.command == zcl::cmd::CONFIGURE_REPORTING_RSP && zcl::all_success(&body) => {
                        self.update_device(ieee, |d| {
                            for (key, config) in entries {
                                d.active_reporting.insert((*key).to_owned(), reporting::ReportingIntervals::from_config(config));
                            }
                        });
                    }
                Ok((header, body)) => warn!(
                    "{ieee} cluster 0x{cluster_id:04x} rejected the reporting configuration (command 0x{:02x}, {body:02x?})",
                    header.command
                ),
                Err(e) => warn!("{ieee} cluster 0x{cluster_id:04x} reporting not configured: {e:#}"),
            }
        }

        drop(_guard);
        for (ep, cluster_id) in extra_binding_targets(&device, &features) {
            if bound.insert((ep, cluster_id)) {
                self.bind(ieee, nwk, device_ieee, ep, cluster_id).await;
            }
        }
        if let Some(ids) = take_tuya_startup_read(&device, &mut reads)
            && let Err(error) = self.read_attributes(nwk, 1, cluster::ON_OFF, None, ids).await
        {
            warn!("{ieee} Tuya startup read failed: {error:#}");
        }
        if let Some((ep, attributes)) = scene_post_bind_read(&device, &features)
            && let Err(error) = self.read_attributes(nwk, ep, cluster::BASIC, None, attributes).await
        {
            warn!("{ieee} Tuya post-bind initialization failed: {error:#}");
        }
        if devices::has_ias_zone(&device)
            && let Some(ep) = device.endpoint_with(cluster::IAS_ZONE)
        {
            self.enroll(ieee, nwk, ep).await;
        }

        for ((ep, cluster_id, manufacturer), attrs) in reads {
            for chunk in attrs.chunks(READ_CHUNK) {
                if let Err(e) = self.read_attributes(nwk, ep, cluster_id, manufacturer, chunk).await {
                    debug!("{ieee} cluster 0x{cluster_id:04x} {chunk:04x?} not read: {e:#}");
                }
            }
        }
    }

    async fn bind(&self, ieee: &str, nwk: u16, device_ieee: Eui64, ep: u8, cluster_id: u16) {
        let bind = retry("Bind", || async move {
            let rsp = self
                .zdo_request(
                    nwk,
                    zdo::cluster::BIND_REQ,
                    zdo::bind_req(device_ieee.0, ep, cluster_id, self.ieee.0, HUB_ENDPOINT),
                )
                .await?;
            zdo::parse_status_rsp(&rsp)
        })
        .await;
        if let Err(e) = bind {
            warn!("{ieee} cluster 0x{cluster_id:04x} not bound: {e:#}");
        }
    }

    /// Enrolls the IAS zone with the hub: writes the CIE address and sends the enroll
    /// response up front (some sensors wait without sending an enroll request)
    async fn enroll(&self, ieee: &str, nwk: u16, ep: u8) {
        let result = enroll_ias_zone(
            &self.ieee.0,
            || self.read_attributes(nwk, ep, cluster::IAS_ZONE, None, IAS_ENROLLMENT_ATTRIBUTES),
            || async {
                let payload = ias_cie_write(&self.ieee.0);
                match self.zcl_request(nwk, ep, cluster::IAS_ZONE, 0x00, zcl::cmd::WRITE_ATTRIBUTES, &payload).await {
                    Ok((header, body))
                        if header.command == zcl::cmd::WRITE_ATTRIBUTES_RSP && zcl::all_success(&body) => {}
                    Ok((_, body)) => warn!("{ieee} rejected the IAS CIE address: {body:02x?}"),
                    Err(e) => warn!("{ieee} IAS CIE address not written: {e:#}"),
                }
            },
            || self.send_enroll_response(nwk, ep, None),
        ).await;
        match result {
            Ok(true) => {}
            Ok(false) => debug!("{ieee} IAS enrollment was not confirmed after readback retries"),
            Err(error) => debug!("{ieee} IAS enrollment readback unavailable: {error:#}"),
        }
    }

    // ---- User actions ----

    /// Writes a feature value: an attribute write, a light command or a Tuya datapoint,
    /// depending on its source. Attribute writes to sleepy devices are queued; returns
    /// `true` when the write waits for the device to wake up.
    pub async fn set(self: &Arc<Self>, ieee: &str, key: &str, value: Json) -> Result<bool> {
        let device = self.device(ieee).context("device not found")?;
        let feature = devices::features(&device)
            .into_iter()
            .find(|f| f.key == key)
            .with_context(|| format!("unknown feature: {key}"))?;
        if feature.endpoint.is_some() && matches!(feature.source, Source::Attr { write: Write::OnOff, .. }) {
            let (endpoint, frame, state) = switch_command(&device, &feature, value)?;
            self.cluster_command_at(&device, endpoint, frame).await?;
            self.update_device(ieee, |device| {
                if let Some(state) = state { device.state.insert(key.to_owned(), state); }
                if let Some(channel) = key.strip_prefix("state_")
                    && let Some(timer) = device.state.get_mut(&format!("countdown_{channel}"))
                {
                    *timer = json!(0);
                }
            });
            return Ok(false);
        }
        let value = if matches!(feature.source, Source::Tuya { .. }) { value } else {
            feature.validate(&device, value)?
        };

        match feature.source {
            Source::Attr {
                write: Write::Attribute,
                ..
            } => {
                if device.rx_on_when_idle {
                    self.write_attribute(&device, &feature, &value).await?;
                    return Ok(false);
                }
                // Most sleepy devices (TRVZB) take it at their next poll, within a second
                // or so: try once and answer like a mains device; queue only if it
                // does not arrive
                if self.take_writing_slot(ieee, SLOT_WAIT).await {
                    let first = self.write_attribute_within(&device, &feature, &value, Some(EAGER_WRITE_WAIT)).await;
                    self.writing.lock().unwrap().remove(ieee);
                    match first {
                        Ok(()) => {
                            // The newer value wins over one still queued
                            let mut pending = self.pending_writes.lock().unwrap();
                            if let Some(values) = pending.get_mut(ieee) {
                                values.remove(key);
                                if values.is_empty() {
                                    pending.remove(ieee);
                                }
                            }
                            drop(pending);
                            self.dirty.notify_one();
                            self.emit_device(ieee);
                            return Ok(false);
                        }
                        Err(e) if !e.is::<NoReply>() => return Err(e),
                        Err(_) => {}
                    }
                }
                self.pending_writes
                    .lock()
                    .unwrap()
                    .entry(ieee.to_owned())
                    .or_default()
                    .insert(key.to_owned(), value);
                self.dirty.notify_one();
                self.emit_device(ieee);
                self.spawn_eager_writes(ieee.to_owned());
                Ok(true)
            }
            Source::Attr { cluster, write, .. } => {
                self.light_command(&device, &feature, cluster, write, &value).await?;
                Ok(false)
            }
            // Validation already refuses these
            Source::Actions(_) | Source::RemoteOnOff(_) => bail!("{} is read-only", feature.label),
            Source::ThermostatSchedule => {
                let Kind::WeeklySchedule {
                    min,
                    max,
                    step,
                    max_transitions,
                } = feature.kind
                else {
                    bail!("expected a weekly schedule kind");
                };
                let limits = crate::thermostat::Limits {
                    min,
                    max,
                    step,
                    max_transitions: usize::from(max_transitions),
                };
                let week = crate::thermostat::parse_week(&value, limits)?;
                let ep = device.endpoint_with(cluster::THERMOSTAT).context("the device has no thermostat cluster")?;
                for payload in crate::thermostat::set_payloads(&week) {
                    let (header, body) = self
                        .zcl_patient(&device, ep, cluster::THERMOSTAT, crate::thermostat::SET_WEEKLY_SCHEDULE, &payload)
                        .await
                        .map_err(|e| no_reply_hint(e, "take the schedule"))?;
                    if header.command == zcl::cmd::DEFAULT_RSP
                        && let Some(status) = zcl::default_response_status(&body)
                        && status != zcl::STATUS_SUCCESS
                    {
                        bail!("the device rejected the schedule (status 0x{status:02x})");
                    }
                }
                info!("{ieee} weekly schedule set: {value}");
                self.update_device(ieee, |d| {
                    let mut merged = d.state.get(key).and_then(Json::as_object).cloned().unwrap_or_default();
                    if let Some(days) = value.as_object() {
                        merged.extend(days.clone());
                    }
                    d.state.insert(key.to_owned(), Json::Object(merged));
                });
                Ok(false)
            }
            Source::Command(devices::Command::HueGradient) => {
                for frame in devices::Command::HueGradient.frames(&value)? {
                    self.cluster_command(&device, frame).await?;
                }
                let mut state = Vec::with_capacity(2);
                if let Some(colors) = value.as_array().map(|_| &value).or_else(|| value.get("colors")) {
                    state.push(("gradient", colors.clone()));
                }
                if let Some(style) = value.get("style").and_then(Json::as_str) {
                    state.push(("gradient_style", json!(style.to_ascii_lowercase())));
                }
                self.set_state_values(ieee, state);
                Ok(false)
            }
            Source::Command(devices::Command::StandardColorEffect) => {
                let part = crate::light_color::effect_or_motion("effect", &value, &serde_json::Map::new(), 0.0)?;
                for step in part.steps {
                    match step {
                        crate::z2m_light::Step::Command {cluster,command,payload} =>
                            self.send_zcl_command(ieee,cluster,command,payload).await?,
                        crate::z2m_light::Step::Read {cluster,attributes,after_ms} => {
                            tokio::time::sleep(Duration::from_millis(after_ms)).await;
                            self.read_attrs(ieee,cluster,&attributes).await?;
                        }
                    }
                }
                Ok(false)
            }
            Source::Command(command) => {
                for frame in command.frames(&value)? {
                    self.cluster_command(&device, frame).await?;
                }
                if let Some(state) = command.state_after(&value) {
                    self.update_device(ieee, |d| {
                        d.state.insert(key.to_owned(), state);
                    });
                }
                Ok(false)
            }
            Source::Tuya { .. } => {
                let _guard = self.tuya_writes.lock().unwrap();
                // Serialize the state read, queue operation and optimistic update
                // so successive toggle requests observe each other's writes.
                let device = self.device(ieee).context("device not found")?;
                let (datapoint, value) = tuya_feature_write(&device, &feature, value)?;
                self.send_tuya_datapoint(&device, datapoint)?;
                // The device's own datapoint report confirms it; the UI need not wait
                self.update_device(ieee, |d| {
                    d.state.insert(key.to_owned(), value);
                });
                Ok(false)
            }
            Source::TuyaSchedule { dp, divisor } => {
                let Kind::Schedule { min, max, step } = feature.kind else {
                    bail!("expected a schedule kind");
                };
                let expected = device.state.get(key).and_then(Json::as_array).map(Vec::len);
                let data = tuya::encode_schedule(&value, expected, (min, max, step), divisor).map_err(|e| anyhow!(e))?;
                let normalized = tuya::decode_schedule(&data, divisor);
                self.send_tuya_datapoint(
                    &device,
                    tuya::Datapoint {
                        id: dp,
                        ty: tuya::dp_type::RAW,
                        data,
                    },
                )?;
                self.update_device(ieee, |d| {
                    d.state.insert(key.to_owned(), normalized);
                });
                Ok(false)
            }
        }
    }

    fn send_tuya_datapoint(&self, device: &Device, datapoint: tuya::Datapoint) -> Result<()> {
        let ep = tuya_endpoint(device).context("the device has no matching Tuya endpoint")?;
        let seq = u16::from(self.next_seq());
        self.queue_tuya_command(device.nwk, ep, tuya::cmd::DATA_REQUEST, &tuya::data_request(seq, &[datapoint]))
    }

    /// Light cluster commands: On/Off, Move to Level (with On/Off), Move to Color Temperature
    async fn light_command(&self, device: &Device, feature: &Feature, cluster_id: u16, write: Write, value: &Json) -> Result<()> {
        // Half-second transition
        let transition: u16 = 5;
        let number = || value.as_f64().unwrap_or_default().round();
        let (command, payload): (u8, Vec<u8>) = match write {
            Write::OnOff => (u8::from(value.as_bool() == Some(true)), vec![]),
            Write::TuyaCountdown => {
                let (ep, frame) = countdown_command(device, feature, value)?;
                return self.cluster_command_at(device, ep, frame).await;
            }
            Write::Level => {
                let level = number().clamp(0.0, 254.0) as u8;
                let mut payload = vec![level];
                payload.extend_from_slice(&transition.to_le_bytes());
                (0x04, payload)
            }
            Write::ColorTemp if devices::catalog::ikea_via_color(device) => {
                (0x07, devices::ikea::color_temperature_payload(number(), transition)?)
            }
            Write::ColorTemp => {
                let mut payload = (number().clamp(0.0, 65_279.0) as u16).to_le_bytes().to_vec();
                payload.extend_from_slice(&transition.to_le_bytes());
                (0x0A, payload)
            }
            Write::No | Write::ReportOnly | Write::Attribute => bail!("{} is not written with a command", feature.label),
        };
        self.cluster_command(
            device,
            CommandFrame {
                cluster: cluster_id,
                manufacturer: None,
                command,
                payload,
            },
        )
        .await?;
        // Reports follow shortly; the UI need not wait
        self.update_device(&device.ieee, |d| {
            d.state.insert(feature.key.to_string(), value.clone());
            if write == Write::Level {
                d.state.insert("on".into(), json!(number() > 0.0));
            }
        });
        Ok(())
    }

    pub(crate) async fn philips_power_on(&self, ieee: &str, message: &serde_json::Map<String, Json>) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        let color = device.endpoint_with(cluster::COLOR);
        let capabilities = if let Some(endpoint) = color {
            self.read_attributes(device.nwk, endpoint, cluster::COLOR, None, &[0x400a]).await?
                .into_iter().find(|record| record.id == 0x400a).and_then(|record| record.value)
                .and_then(|value| value.as_i64()).unwrap_or_default() as u16
        } else { 0 };
        let plan = devices::philips::power_on(message, color.is_some(), capabilities)?;
        for write in plan.writes {
            let ep = device.endpoint_with(write.cluster).context("device has no Philips startup cluster")?;
            let (header, body) = self.zcl_request_with(device.nwk, ep, write.cluster, 0, write.manufacturer,
                write.command, &write.payload).await?;
            if header.command != zcl::cmd::WRITE_ATTRIBUTES_RSP || !zcl::all_success(&body) {
                bail!("Philips startup setting rejected");
            }
        }
        self.set_state_values(ieee, vec![("hue_power_on_behavior", plan.state)]);
        Ok(())
    }

    pub(crate) async fn send_philips_command(&self, ieee: &str, frame: CommandFrame) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        self.cluster_command(&device, frame).await
    }

    pub(crate) async fn read_philips_state(&self, ieee: &str) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        let cluster = devices::philips::HUE_EFFECT_CLUSTER;
        let ep = device.endpoint_with(cluster).context("device has no Philips2 endpoint")?;
        self.read_attributes(device.nwk, ep, cluster, Some(devices::philips::SIGNIFY), &[2]).await.map(drop)
    }

    /// Sends a cluster-specific command and checks the device's Default Response
    async fn cluster_command(&self, device: &Device, frame: CommandFrame) -> Result<()> {
        let ep = device.endpoint_with(frame.cluster).context("the device does not support this command")?;
        self.cluster_command_at(device, ep, frame).await
    }

    async fn cluster_command_at(&self, device: &Device, ep: u8, frame: CommandFrame) -> Result<()> {
        let (header, body) = self
            .zcl_request_with(
                device.nwk,
                ep,
                frame.cluster,
                zcl::FC_CLUSTER_SPECIFIC,
                frame.manufacturer,
                frame.command,
                &frame.payload,
            )
            .await?;
        if header.command == zcl::cmd::DEFAULT_RSP
            && let Some(status) = zcl::default_response_status(&body)
            && status != zcl::STATUS_SUCCESS
        {
            bail!("the device rejected the command (status 0x{status:02x})");
        }
        // A regular On, Off or Toggle cancels a Tuya countdown.
        if frame.cluster == cluster::ON_OFF && frame.command <= 0x02 && device.state.contains_key("countdown") {
            self.set_state_values(&device.ieee, vec![("countdown", json!(0))]);
        }
        Ok(())
    }

    async fn write_attribute(&self, device: &Device, feature: &Feature, value: &Json) -> Result<()> {
        self.write_attribute_within(device, feature, value, None).await
    }

    async fn write_attribute_within(&self, device: &Device, feature: &Feature, value: &Json, wait: Option<Duration>) -> Result<()> {
        let (ep, frame) = attribute_write_frame(device, feature, value)?;
        let control = if frame.cluster == 0xe001 && feature.key == "switch_type" &&
            devices::catalog::tuya_switch_channels(device) > 0 { 0x10 } else { 0 };
        let (header, body) = self
            .zcl_request_within(device.nwk, ep, frame.cluster, control, frame.manufacturer, frame.command, &frame.payload, wait)
            .await?;
        if header.command != zcl::cmd::WRITE_ATTRIBUTES_RSP || !zcl::all_success(&body) {
            bail!("the device rejected the value ({body:02x?})");
        }
        info!("{} {} = {value}", device.ieee, feature.key);
        self.update_device(&device.ieee, |d| {
            d.state.insert(feature.key.to_string(), value.clone());
        });
        Ok(())
    }

    /// Factory resets Hue lights by serial number: opens joining first (so the reset light
    /// can join right away), broadcasts the inter-PAN request on every channel and
    /// returns to the network channel. Network traffic waits meanwhile (~20 s).
    pub async fn hue_factory_reset(self: &Arc<Self>, serials: &[String]) -> Result<()> {
        if serials.is_empty() || serials.len() > 8 {
            bail!("enter 1-8 serial numbers");
        }
        let numbers = serials
            .iter()
            .map(|s| crate::hue_reset::parse_serial(s))
            .collect::<Result<Vec<_>>>()?;
        let network = self.data.lock().unwrap().network.clone().context("no network")?;
        let extended_pan_id = parse_eui64(&network.extended_pan_id)?;

        self.permit_join(MAX_PERMIT_SECONDS)?;
        info!("Hue factory reset request: {serials:?}");

        let radio = self.phy.lock().await;
        let mut result = Ok(());
        for (i, &channel) in crate::hue_reset::CHANNELS.iter().enumerate() {
            if let Err(e) = radio.set_channel(channel).await {
                result = Err(anyhow!("cannot switch to channel {channel}: {e}"));
                break;
            }
            let psdu = crate::hue_reset::reset_frame(
                i as u8,
                network.pan_id,
                &self.ieee,
                &extended_pan_id,
                &numbers,
            );
            let Ok(psdu) = Psdu::from_slice(&psdu) else {
                result = Err(anyhow!("Hue reset frame is too long"));
                break;
            };
            // Broadcasts are not acknowledged; send twice per channel to be safe
            for _ in 0..2 {
                let frame = TxFrame {
                    psdu: psdu.clone(),
                    channel: None,
                    csma_ca: true,
                    max_frame_retries: 0,
                    max_csma_backoffs: 4,
                    security_processed: true,
                    tx_at: None,
                };
                if let Err(e) = radio.transmit(frame).await {
                    warn!("Hue reset on channel {channel}: send failed: {e}");
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
        // Return to the network channel no matter what
        let restore = radio.set_channel(network.channel).await;
        drop(radio);
        restore.map_err(|e| anyhow!("cannot return to the network channel ({}): {e}", network.channel))?;
        info!("Hue reset request sent on every channel");
        result
    }

    /// A mains-powered device is interviewed now, a sleepy one at its next wake-up;
    /// returns `true` when waiting for the wake-up
    pub fn reinterview(self: &Arc<Self>, ieee: &str) -> Result<bool> {
        let device = self.device(ieee).context("device not found")?;
        if device.rx_on_when_idle {
            self.spawn_interview_after(ieee.to_owned(), Duration::ZERO);
            return Ok(false);
        }
        self.wake_interviews.lock().unwrap().insert(ieee.to_owned());
        self.emit_device(ieee);
        Ok(true)
    }

    pub fn permit_join(self: &Arc<Self>, seconds: u8) -> Result<()> {
        let seconds = seconds.min(MAX_PERMIT_SECONDS);
        self.stack.permit_joins(u64::from(seconds), true);

        // Tell the routers too, so devices can join through the nearest light
        let mut data = vec![self.next_seq()];
        data.extend(zdo::mgmt_permit_joining_req(seconds));
        self.stack
            .send_aps_broadcast(
                Nwk(0xFFFC),
                ZDO_PROFILE,
                zdo::cluster::MGMT_PERMIT_JOINING_REQ,
                0,
                0,
                RADIUS,
                data,
                TxPriority::UserNormal,
            )
            .map_err(|e| anyhow!("cannot broadcast the permit join: {e:?}"))?;

        let until = (seconds > 0).then(|| Instant::now() + Duration::from_secs(u64::from(seconds)));
        *self.permit_until.lock().unwrap() = until;
        info!("Permit join: {seconds} s");
        let _ = self.events.send(Event::PermitJoin {
            remaining: u64::from(seconds),
        });

        if seconds > 0 {
            let hub = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(u64::from(seconds))).await;
                if hub.permit_remaining() == 0 {
                    let _ = hub.events.send(Event::PermitJoin { remaining: 0 });
                }
            });
        }
        Ok(())
    }

    pub fn permit_remaining(&self) -> u64 {
        self.permit_until
            .lock()
            .unwrap()
            .map_or(0, |until| until.saturating_duration_since(Instant::now()).as_secs())
    }

    /// A device that just sent something is awake: perform its pending writes now. A value
    /// stays queued until the device confirms it; a failed write is retried at the next
    /// wake-up.
    fn flush_pending_writes(self: &Arc<Self>, nwk: u16) {
        let Some(device) = self.data.lock().unwrap().devices.values().find(|d| d.nwk == nwk).cloned() else {
            return;
        };
        let Some(pending) = self.pending_writes.lock().unwrap().get(&device.ieee).cloned() else {
            return;
        };
        // The write's own response lands here too; never start a second concurrent write
        if !self.writing.lock().unwrap().insert(device.ieee.clone()) {
            return;
        }
        let hub = self.clone();
        tokio::spawn(async move {
            for (key, error) in hub.process_pending(&device, pending, None).await {
                if error.is::<reporting::ReportingRejected>() {
                    warn!("{} {key} rejected: {error:#}", device.ieee);
                } else {
                    warn!("{} {key} not completed, retrying at the next wake-up: {error:#}", device.ieee);
                }
            }
            hub.writing.lock().unwrap().remove(&device.ieee);
            hub.emit_device(&device.ieee);
        });
    }

    /// Processes queued requests while holding the device's `writing` slot.
    async fn process_pending(
        &self,
        device: &Device,
        pending: BTreeMap<String, Json>,
        wait: Option<Duration>,
    ) -> Vec<(String, anyhow::Error)> {
        let features = devices::features(device);
        let mut failures = Vec::new();
        for (key, value) in pending {
            let result = if key == FIRMWARE_REFRESH {
                self.refresh_ota_firmware(&device.ieee, &value).await
            } else if let Some(attribute) = key.strip_prefix(reporting::REPORTING_WRITE_PREFIX) {
                self.write_pending_reporting(&device.ieee, attribute, &value, wait).await
            } else if let Some(attribute) = key.strip_prefix(reporting::REPORTING_READ_PREFIX) {
                self.read_pending_reporting(&device.ieee, attribute, wait).await
            } else {
                let Some(feature) = features.iter().find(|f| f.key == key.as_str()) else {
                    continue;
                };
                self.write_attribute_within(device, feature, &value, wait).await
            };
            // A rejected reporting request is final. An unanswered one keeps
            // its place in the queue until the device wakes.
            if result.is_ok() || result.as_ref().is_err_and(|error| error.is::<reporting::ReportingRejected>())
            {
                settle_pending(&mut self.pending_writes.lock().unwrap(), &device.ieee, &key, &value);
                self.dirty.notify_one();
            }
            if let Err(e) = result {
                failures.push((key, e));
            }
        }
        failures
    }

    /// Waits up to `wait` for the device's write slot (one write at a time per device)
    async fn take_writing_slot(&self, ieee: &str, wait: Duration) -> bool {
        let started = Instant::now();
        loop {
            if self.writing.lock().unwrap().insert(ieee.to_owned()) {
                return true;
            }
            if started.elapsed() >= wait {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    /// A sleepy device takes a frame when it next polls its parent, and the frame waits
    /// for that only 7.68 s. Devices that poll every few seconds (TRVZB) get their writes
    /// right away this way, as with Zigbee2MQTT; the attempts repeat for a while, after
    /// which the queue waits for the device's next wake-up.
    fn spawn_eager_writes(self: &Arc<Self>, ieee: String) {
        if !self.eager_writes.lock().unwrap().insert(ieee.clone()) {
            return; // the running attempts pick up the new value
        }
        let hub = self.clone();
        tokio::spawn(async move {
            let started = Instant::now();
            let mut attempt = 0;
            while started.elapsed() < EAGER_WRITE_WINDOW {
                let Some(pending) = hub.pending_writes.lock().unwrap().get(&ieee).cloned() else {
                    break;
                };
                let Some(device) = hub.device(&ieee) else {
                    break;
                };
                if !hub.writing.lock().unwrap().insert(ieee.clone()) {
                    // A wake-up write is under way
                    tokio::time::sleep(Duration::from_secs(1)).await;
                    continue;
                }
                attempt += 1;
                let failures = hub.process_pending(&device, pending, Some(EAGER_WRITE_WAIT)).await;
                hub.writing.lock().unwrap().remove(&ieee);
                hub.emit_device(&ieee);
                if failures.is_empty() {
                    info!(
                        "{ieee} request completed in {:.1} s (attempt {attempt})",
                        started.elapsed().as_secs_f32()
                    );
                    break;
                }
                // A rejection is final; only a missing reply is worth repeating
                if failures.iter().any(|(_, e)| !e.is::<NoReply>()) {
                    for (key, e) in &failures {
                        warn!("{ieee} {key} not written: {e:#}");
                    }
                    break;
                }
            }
            if hub.pending_writes.lock().unwrap().contains_key(&ieee) {
                info!("{ieee} request pending after {} s; waiting for its next wake-up", EAGER_WRITE_WINDOW.as_secs());
            }
            hub.eager_writes.lock().unwrap().remove(&ieee);
        });
    }

    fn check_control_name(data: &Persisted, name: &str, device: Option<&str>, group: Option<u16>) -> Result<()> {
        if name.is_empty() || name.chars().count() > 64 {
            bail!("the name must be 1-64 characters");
        }
        let topic = crate::mqtt::topic_name(name);
        if topic.starts_with("group:") {
            bail!("names starting with group: are reserved");
        }
        let device_conflict = data.devices.values().any(|d| {
            Some(d.ieee.as_str()) != device && (crate::mqtt::topic_name(&d.name) == topic || d.ieee == topic)
        });
        let group_conflict = data.groups.iter().any(|g| {
            Some(g.id) != group && crate::mqtt::topic_name(&g.name) == topic
        });
        if device_conflict || group_conflict {
            bail!("the MQTT name \"{topic}\" is already used by a device or group");
        }
        Ok(())
    }

    pub fn rename(&self, ieee: &str, name: &str) -> Result<()> {
        let name = name.trim();
        {
            let mut data = self.data.lock().unwrap();
            Self::check_control_name(&data, name, Some(ieee), None)?;
            let device = data.devices.get_mut(ieee).context("device not found")?;
            device.name = name.to_owned();
        }
        self.emit_device(ieee);
        self.dirty.notify_one();
        Ok(())
    }

    /// Asks the device to leave the network and deletes its records
    /// As in Zigbee2MQTT: a normal removal asks the device to leave and forgets it once
    /// it confirms; `force` only forgets it (for a device that is gone or silent). A
    /// sleepy device gets the request repeated for a while, so a button press that wakes
    /// it lets it answer.
    pub async fn remove(self: &Arc<Self>, ieee: &str, force: bool) -> Result<()> {
        anyhow::ensure!(!self.ota.lock().unwrap().as_ref().is_some_and(|active|active.ieee==ieee),
            "cancel the device firmware update before removing it");
        let device = self.device(ieee).context("device not found")?;
        if !force {
            let device_ieee = parse_eui64(ieee)?;
            let rsp = self
                .zdo_patient(&device, zdo::cluster::MGMT_LEAVE_REQ, zdo::mgmt_leave_req(device_ieee.0))
                .await
                .map_err(|e| {
                    if e.is::<NoReply>() {
                        anyhow!(
                            "the device did not confirm leaving. Wake it up (battery devices: press its button) and \
                             try again, or use force remove"
                        )
                    } else {
                        e
                    }
                })?;
            zdo::parse_status_rsp(&rsp)
                .map_err(|e| anyhow!("the device refused to leave ({e:#}); use force remove to delete it anyway"))?;
            info!("{ieee} left the network");
        }
        self.forget(ieee);
        info!("{ieee} removed{}", if force { " (forced)" } else { "" });
        Ok(())
    }

    // ---- Groups ----

    pub fn groups(&self) -> Vec<store::Group> {
        self.data.lock().unwrap().groups.clone()
    }

    fn groups_changed(&self) {
        self.dirty.notify_one();
        let _ = self.events.send(Event::Groups { groups: self.groups() });
    }

    /// A new, empty group with an ID that has not been retired.
    pub fn create_group(&self, name: &str) -> Result<u16> {
        let name = name.trim();
        let id = {
            let mut data = self.data.lock().unwrap();
            Self::check_control_name(&data, name, None, None)?;
            let id = data.next_group_id().context("no free group id")?;
            data.groups.push(store::Group {
                id,
                name: name.to_owned(),
                members: Vec::new(),
                matter: false,
            });
            id
        };
        info!("Group {id} \"{name}\" created");
        self.groups_changed();
        Ok(id)
    }

    pub fn rename_group(&self, id: u16, name: &str) -> Result<()> {
        let name = name.trim();
        {
            let mut data = self.data.lock().unwrap();
            Self::check_control_name(&data, name, None, Some(id))?;
            let group = data.groups.iter_mut().find(|g| g.id == id).context("group not found")?;
            group.name = name.to_owned();
        }
        self.groups_changed();
        Ok(())
    }

    pub fn set_group_matter(&self, id: u16, enabled: bool) -> Result<()> {
        {
            let mut data = self.data.lock().unwrap();
            let group = data.groups.iter_mut().find(|g| g.id == id).context("group not found")?;
            group.matter = enabled;
        }
        self.groups_changed();
        Ok(())
    }

    /// Asks every member to leave, then retires the ID. Devices can retain group
    /// memberships or bindings even after the group has been removed from Zhub.
    pub async fn delete_group(&self, id: u16) -> Result<()> {
        let _scene_lock=self.scene_lock.lock().await;
        let members = {
            let data = self.data.lock().unwrap();
            data.groups.iter().find(|g| g.id == id).context("group not found")?.members.clone()
        };
        for member in members {
            if let Err(e) = self.group_membership(id, &member, false).await {
                warn!("{} did not leave group {id}: {e:#}", member.ieee);
            }
        }
        {
            let mut data=self.data.lock().unwrap();
            data.groups.retain(|g| g.id != id);
            data.scenes.retain(|s|s.group_id!=id);
            data.retired_group_ids.insert(id);
        }
        info!("Group {id} deleted");
        self.groups_changed();
        Ok(())
    }

    /// ZCL Groups cluster: Add Group / Remove Group on the member's endpoint
    async fn group_membership(&self, id: u16, member: &store::GroupMember, add: bool) -> Result<()> {
        let device = self.device(&member.ieee).context("device not found")?;
        let serves_groups = device
            .endpoints
            .iter()
            .any(|ep| ep.id == member.ep && ep.in_clusters.contains(&cluster::GROUPS));
        if !serves_groups {
            bail!("{} endpoint {} has no Groups cluster", device.name, member.ep);
        }
        let mut payload = id.to_le_bytes().to_vec();
        if add {
            payload.push(0); // empty group name
        }
        let command = if add { 0x00 } else { 0x03 };
        let (header, body) = self
            .zcl_request(device.nwk, member.ep, cluster::GROUPS, zcl::FC_CLUSTER_SPECIFIC, command, &payload)
            .await?;
        // The response carries the status first; an existing membership on add and a
        // missing one on remove are what was asked for
        let status = if header.command == zcl::cmd::DEFAULT_RSP {
            zcl::default_response_status(&body)
        } else {
            body.first().copied()
        };
        match status {
            Some(zcl::STATUS_SUCCESS) => Ok(()),
            Some(0x8A) if add => Ok(()),
            Some(0x8B) if !add => Ok(()),
            Some(status) => bail!("the device refused (status 0x{status:02x})"),
            None => bail!("malformed response"),
        }
    }

    pub async fn set_group_member(&self, id: u16, ieee: &str, ep: u8, add: bool) -> Result<()> {
        let _scene_lock=self.scene_lock.lock().await;
        if !self.data.lock().unwrap().groups.iter().any(|g| g.id == id) {
            bail!("group not found");
        }
        let member = store::GroupMember { ieee: ieee.to_owned(), ep };
        self.group_membership(id, &member, add).await?;
        {
            let mut data = self.data.lock().unwrap();
            let group = data.groups.iter_mut().find(|g| g.id == id).context("group not found")?;
            group.members.retain(|m| *m != member);
            if add {
                group.members.push(member);
            } else {
                data.scenes.retain(|s|!(s.group_id==id && s.ieee==ieee && s.ep==ep));
            }
        }
        info!("{ieee} ep {ep} {} group {id}", if add { "joined" } else { "left" });
        self.groups_changed();
        Ok(())
    }

    /// One multicast frame for the whole group: light controls or identification.
    /// The members' states are updated at once; their reports confirm shortly.
    pub fn set_group(&self, id: u16, key: &str, value: &Json) -> Result<()> {
        let transition: u16 = 5;
        let members = {
            let data = self.data.lock().unwrap();
            data.groups.iter().find(|g| g.id == id).context("group not found")?.members.clone()
        };
        let member_devices: Vec<Device> = members.iter().filter_map(|m| self.device(&m.ieee)).collect();
        // The narrowest limits of the members (e.g. Hue lights start brightness at 2)
        let limits = |feature_key: &str| {
            let mut low = f64::MIN;
            let mut high = f64::MAX;
            for device in &member_devices {
                if let Some(feature) = devices::features(device).into_iter().find(|f| f.key == feature_key) {
                    let (min, max) = feature.range(device);
                    low = low.max(min.unwrap_or(f64::MIN));
                    high = high.min(max.unwrap_or(f64::MAX));
                }
            }
            (low, high)
        };
        let number = || value.as_f64().filter(|v| v.is_finite()).context("expected a number");
        let (cluster_id, command, payload, state): (u16, u8, Vec<u8>, Vec<(&str, Json)>) = match key {
            "identify" => {
                let device = member_devices.iter().find(|device| {
                    devices::features(device).iter().any(|feature| feature.key == "identify")
                }).context("no group member supports identification")?;
                devices::common::IDENTIFY.validate(device, value.clone())?;
                let frame = devices::common::identify_frame();
                (frame.cluster, frame.command, frame.payload, Vec::new())
            }
            "on" => {
                let on = value.as_bool().context("expected true or false")?;
                (cluster::ON_OFF, u8::from(on), vec![], vec![("on", json!(on))])
            }
            "level" => {
                let (low, high) = limits("level");
                let level = number()?.round().clamp(low.max(1.0), high.min(254.0));
                let mut payload = vec![level as u8];
                payload.extend_from_slice(&transition.to_le_bytes());
                (cluster::LEVEL, 0x04, payload, vec![("level", json!(level)), ("on", json!(true))])
            }
            "color_temp" => {
                let (low, high) = limits("color_temp");
                let mired = number()?.round().clamp(low.max(0.0), high.min(65_279.0));
                let mut payload = (mired as u16).to_le_bytes().to_vec();
                payload.extend_from_slice(&transition.to_le_bytes());
                (cluster::COLOR, 0x0A, payload, vec![("color_temp", json!(mired))])
            }
            _ => bail!("unknown group control: {key}"),
        };
        let frame = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            command,
            &payload,
        );
        self.stack
            .send_aps_groupcast(id, HA_PROFILE, cluster_id, HUB_ENDPOINT, RADIUS, frame, TxPriority::UserNormal)
            .map_err(|e| anyhow!("cannot send to the group: {e:?}"))?;
        self.note_ota_foreground();
        info!("Group {id} {key} = {value}");
        for device in member_devices {
            // Only members that have the feature
            let features = devices::features(&device);
            self.update_device(&device.ieee, |d| {
                for (k, v) in &state {
                    if features.iter().any(|f| f.key == *k) {
                        d.state.insert((*k).to_owned(), v.clone());
                    }
                }
            });
        }
        Ok(())
    }

    /// A ZDO request that a sleepy device may answer only once a button press wakes it:
    /// repeated for a while, each attempt waiting as long as the parent keeps the frame
    async fn zdo_patient(&self, device: &Device, cluster_id: u16, payload: Vec<u8>) -> Result<Vec<u8>> {
        let (window, wait) = if device.rx_on_when_idle {
            (Duration::ZERO, None)
        } else {
            (SLEEPY_REQUEST_WINDOW, Some(EAGER_WRITE_WAIT))
        };
        let started = Instant::now();
        loop {
            match self.zdo_request_within(device.nwk, cluster_id, payload.clone(), wait).await {
                Err(e) if e.is::<NoReply>() && started.elapsed() < window => {}
                answer => return answer,
            }
        }
    }

    /// A cluster-specific command, repeated for a sleepy device like `zdo_patient`
    async fn zcl_patient(&self, device: &Device, ep: u8, cluster_id: u16, command: u8, payload: &[u8]) -> Result<(zcl::Header, Vec<u8>)> {
        let (window, wait) = if device.rx_on_when_idle {
            (Duration::ZERO, None)
        } else {
            (SLEEPY_REQUEST_WINDOW, Some(EAGER_WRITE_WAIT))
        };
        let started = Instant::now();
        loop {
            match self
                .zcl_request_within(device.nwk, ep, cluster_id, zcl::FC_CLUSTER_SPECIFIC, None, command, payload, wait)
                .await
            {
                Err(e) if e.is::<NoReply>() && started.elapsed() < window => {}
                answer => return answer,
            }
        }
    }

    /// Keep the web scan running when a client disconnects or a proxy closes a request.
    pub fn start_web_scan(self: &Arc<Self>, routes: bool) -> Result<u64> {
        let mut scan = self.web_scan.lock().unwrap();
        if let Some(active) = scan.as_ref().filter(|scan| scan.result.is_none()) {
            anyhow::ensure!(active.routes == routes, "A scan with different route settings is already running");
            return Ok(active.id);
        }
        let id = scan.as_ref().map_or(1, |scan| scan.id + 1);
        *scan = Some(WebScan { id, routes, result: None });
        let hub = self.clone();
        tokio::spawn(async move {
            let map = Arc::new(hub.network_map(routes).await);
            if let Some(scan) = hub.web_scan.lock().unwrap().as_mut().filter(|scan| scan.id == id) {
                scan.result = Some(map);
            }
        });
        Ok(id)
    }

    pub fn web_scan_result(&self, id: u64) -> Result<Option<Arc<crate::networkmap::NetworkMap>>> {
        let scan = self.web_scan.lock().unwrap();
        let scan = scan.as_ref().filter(|scan| scan.id == id).context("Scan result is no longer available; scan again")?;
        Ok(scan.result.clone())
    }

    /// Zigbee2MQTT's network scan: the hub's own tables, then every router's neighbor
    /// table (and routing table with `routes`), a second apart; a failed read is retried
    /// once after 5 s and noted in the node's `failed`
    pub async fn network_map(&self, routes: bool) -> crate::networkmap::NetworkMap {
        use crate::networkmap::{self as nm, Address, Node, Scanned};
        use ziggurat_driver::zigbee_stack::NwkDeviceType;

        let _one_at_a_time = self.scanning.lock().await;
        info!("Network scan started (routes: {routes})");
        let hub = nm::eui64_hex(&eui64_to_string(&self.ieee));
        let mut nodes = vec![Node {
            ieee_addr: hub.clone(),
            friendly_name: "Coordinator".into(),
            kind: "Coordinator",
            network_address: 0,
            manufacturer_name: None,
            model_id: None,
            failed: Vec::new(),
            last_seen: None,
            definition: None,
        }];
        let own = {
            let core = self.stack.state.core.lock();
            let neighbors = core
                .nib
                .neighbors
                .entries()
                .map(|e| nm::Neighbor {
                    eui64: nm::eui64_hex(&eui64_to_string(&e.extended_address)),
                    nwk_address: e.network_address.as_u16(),
                    device_type: match e.device_type {
                        NwkDeviceType::Coordinator => 0,
                        NwkDeviceType::Router => 1,
                        NwkDeviceType::EndDevice => 2,
                    },
                    rx_on_when_idle: u8::from(e.rx_on_when_idle),
                    relationship: e.relationship as u8,
                    permit_joining: 2,
                    // The coordinator is at depth 0, its neighbors at 1
                    depth: 1,
                    lqi: e.lqas.median().unwrap_or(0),
                })
                .collect();
            let own_routes = if routes {
                core.nib
                    .routing
                    .entries()
                    .map(|r| nm::Route {
                        destination_address: r.destination.as_u16(),
                        status: nm::route_status(r.status as u8),
                        next_hop: r.next_hop_address.as_u16(),
                    })
                    .collect()
            } else {
                Vec::new()
            };
            Scanned {
                target: Address {
                    ieee_addr: hub,
                    network_address: 0,
                },
                neighbors,
                routes: own_routes,
            }
        };
        let mut scans = vec![own];

        let mut devices: Vec<Device> = self.data.lock().unwrap().devices.values().cloned().collect();
        devices.sort_by(|a, b| a.name.cmp(&b.name));
        for device in devices {
            let mut failed = Vec::new();
            if device.router {
                // Zigbee2MQTT pauses between devices to spare the network
                tokio::time::sleep(Duration::from_secs(1)).await;
                let target = Address {
                    ieee_addr: nm::eui64_hex(&device.ieee),
                    network_address: device.nwk,
                };
                let neighbors = match self.read_table(device.nwk, zdo::cluster::MGMT_LQI_REQ, nm::parse_lqi_rsp).await {
                    Ok(n) => n,
                    Err(e) => {
                        warn!("Network scan: no neighbor table from {} ({e:#})", device.name);
                        failed.push("lqi");
                        Vec::new()
                    }
                };
                let device_routes = if routes {
                    match self.read_table(device.nwk, zdo::cluster::MGMT_RTG_REQ, nm::parse_rtg_rsp).await {
                        Ok(r) => r,
                        Err(e) => {
                            warn!("Network scan: no routing table from {} ({e:#})", device.name);
                            failed.push("routingTable");
                            Vec::new()
                        }
                    }
                } else {
                    Vec::new()
                };
                if !failed.contains(&"lqi") {
                    scans.push(Scanned {
                        target,
                        neighbors,
                        routes: device_routes,
                    });
                }
            }
            let definition = devices::definition_info(&device).map(|d| nm::Definition {
                model: device.model.clone().unwrap_or_default(),
                vendor: d.vendor.to_string(),
                description: d.description.to_string(),
                supports: devices::features(&device).iter().map(|f| f.key.as_str()).collect::<Vec<_>>().join(", "),
            });
            nodes.push(Node {
                ieee_addr: nm::eui64_hex(&device.ieee),
                friendly_name: device.name.clone(),
                kind: if device.router { "Router" } else { "EndDevice" },
                network_address: device.nwk,
                manufacturer_name: device.manufacturer.clone(),
                model_id: device.model.clone(),
                failed,
                last_seen: device.last_seen.map(|s| s * 1000),
                definition,
            });
        }
        let links = nm::links(&scans, &nodes);
        info!("Network scan finished: {} devices, {} links", nodes.len(), links.len());
        nm::NetworkMap { nodes, links }
    }

    /// Reads a paged ZDO management table (Mgmt_Lqi, Mgmt_Rtg); one retry after 5 s
    async fn read_table<T>(&self, nwk: u16, cluster_id: u16, parse: fn(&[u8]) -> Result<(u8, Vec<T>)>) -> Result<Vec<T>> {
        let read = async || -> Result<Vec<T>> {
            let mut all = Vec::new();
            for _ in 0..32 {
                let rsp = self.zdo_request(nwk, cluster_id, vec![all.len() as u8]).await?;
                let (total, page) = parse(&rsp)?;
                let empty = page.is_empty();
                all.extend(page);
                if empty || all.len() >= usize::from(total) {
                    break;
                }
            }
            Ok(all)
        };
        match read().await {
            Ok(all) => Ok(all),
            Err(_) => {
                // The network may be busy: let it settle, as Zigbee2MQTT does
                tokio::time::sleep(Duration::from_secs(5)).await;
                read().await
            }
        }
    }

    /// The device's binding table, destinations named where known
    pub async fn bindings(&self, ieee: &str) -> Result<Vec<BindingView>> {
        let device = self.device(ieee).context("device not found")?;
        let mut all = Vec::new();
        // The table comes in pages; a page holds a few entries
        for _ in 0..16 {
            let rsp = self
                .zdo_patient(&device, zdo::cluster::MGMT_BIND_REQ, zdo::mgmt_bind_req(all.len() as u8))
                .await
                .map_err(|e| no_reply_hint(e, "read the bindings"))?;
            let (total, page) = zdo::parse_mgmt_bind_rsp(&rsp)
                .map_err(|e| anyhow!("the device does not report its bindings ({e:#})"))?;
            let empty = page.is_empty();
            all.extend(page);
            if empty || all.len() >= usize::from(total) {
                break;
            }
        }
        let hub = eui64_to_string(&self.ieee);
        let data = self.data.lock().unwrap();
        Ok(all
            .into_iter()
            .map(|binding| {
                let dst_name = match (binding.group, binding.dst_ieee.as_deref()) {
                    (Some(group), _) => data.groups.iter().find(|g| g.id == group).map(|g| g.name.clone()),
                    (None, Some(dst)) if dst == hub => Some("Hub".to_owned()),
                    (None, Some(dst)) => data.devices.get(dst).map(|d| d.name.clone()),
                    (None, None) => None,
                };
                BindingView { binding, dst_name }
            })
            .collect())
    }

    /// Binds (or unbinds) a cluster of the device to the hub or another device; the
    /// binding lives in the device's own table, so it works without the hub
    pub async fn set_binding(&self, ieee: &str, src_ep: u8, cluster_id: u16, dst: &str, dst_ep: u8, unbind: bool) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        let src = parse_eui64(ieee)?;
        let payload = if let Some(group) = dst.strip_prefix("group:") {
            let group: u16 = group.parse().context("invalid group id")?;
            zdo::bind_req_group(src.0, src_ep, cluster_id, group)
        } else if dst == "hub" {
            zdo::bind_req(src.0, src_ep, cluster_id, self.ieee.0, HUB_ENDPOINT)
        } else {
            zdo::bind_req(src.0, src_ep, cluster_id, parse_eui64(dst)?.0, dst_ep)
        };
        let request = if unbind { zdo::cluster::UNBIND_REQ } else { zdo::cluster::BIND_REQ };
        let what = if unbind { "unbind" } else { "bind" };
        let rsp = self
            .zdo_patient(&device, request, payload)
            .await
            .map_err(|e| no_reply_hint(e, what))?;
        zdo::parse_status_rsp(&rsp).map_err(|e| anyhow!("the device refused to {what} cluster 0x{cluster_id:04x} ({e:#})"))?;
        info!("{ieee} {what} ep {src_ep} cluster 0x{cluster_id:04x} → {dst} ep {dst_ep}");
        Ok(())
    }

    fn forget(&self, ieee: &str) {
        {
            let mut data = self.data.lock().unwrap();
            data.devices.remove(ieee);
            data.scenes.retain(|s|s.ieee!=ieee);
            data.link_keys.retain(|k| k.ieee != ieee);
            data.children.retain(|c| c.ieee != ieee);
            for group in &mut data.groups {
                group.members.retain(|m| m.ieee != ieee);
            }
        }
        self.pending_writes.lock().unwrap().remove(ieee);
        self.tuya_announce_queries.lock().unwrap().remove(ieee);
        self.ikea_announces.lock().unwrap().remove(ieee);
        let _ = self.events.send(Event::Removed {
            ieee: ieee.to_owned(),
        });
        self.dirty.notify_one();
    }

    // ---- Persistence ----

    async fn saver(self: Arc<Self>) {
        let mut flush_network = tokio::time::interval(Duration::from_secs(300));
        flush_network.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        flush_network.tick().await;
        loop {
            tokio::select! {
                _ = self.dirty.notified() => tokio::time::sleep(SAVE_DELAY).await,
                _ = flush_network.tick() => {
                    if !self.deferred_network_save.load(Ordering::Relaxed) {
                        continue;
                    }
                }
            }
            if let Err(e) = self.save_now().await {
                warn!("State not saved: {e:#}");
            }
        }
    }

    pub fn backup_state(&self) -> Persisted {
        self.snapshot()
    }

    fn snapshot(&self) -> Persisted {
        let mut snapshot = self.data.lock().unwrap().clone();
        snapshot.pending_writes = self
            .pending_writes
            .lock()
            .unwrap()
            .iter()
            .map(|(ieee, values)| (ieee.clone(), values.clone()))
            .collect();
        snapshot
    }

    pub async fn save_now(self: &Arc<Self>) -> Result<()> {
        let hub = self.clone();
        tokio::task::spawn_blocking(move || {
            // Take the snapshot after acquiring the lock so a later write cannot
            // replace a newer snapshot while the service is shutting down.
            let _guard = hub.save_lock.lock().unwrap();
            let deferred = hub.deferred_network_save.swap(false, Ordering::Relaxed);
            let result = hub.snapshot().save(&hub.state_path);
            if result.is_err() && deferred {
                hub.deferred_network_save.store(true, Ordering::Relaxed);
            }
            result
        }).await??;
        Ok(())
    }

    pub async fn stop_stack(&self) {
        if tokio::time::timeout(Duration::from_secs(5), self.stack.shutdown()).await.is_err() {
            warn!("Zigbee stack did not finish shutting down");
        }
    }
}

#[cfg(test)]
mod parity;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Endpoint;

    #[test]
    fn legacy_relay_binding_respects_dp_only_and_partial_layouts() {
        let targets = |channels, supported| (1..=6).filter(|ep|
            legacy_relay_binding(channels, *ep, supported)).collect::<Vec<_>>();
        assert_eq!(targets(1, true), [1]);
        assert!(targets(2, false).is_empty());
        assert_eq!(targets(2, true), [1,2]);
        assert_eq!(targets(3, true), [1,2]);
        assert_eq!(targets(4, true), [1,2,3,4]);
    }

    #[test]
    fn unrelated_zcl_reports_cannot_complete_a_pending_write() {
        use zcl::cmd::*;
        let request = zcl::Header { frame_control: 0, manufacturer: None, seq: 42, command: WRITE_ATTRIBUTES };
        let reply = zcl::Header { frame_control: zcl::FC_SERVER_TO_CLIENT, command: WRITE_ATTRIBUTES_RSP, ..request };
        let report = zcl::Header { command: REPORT_ATTRIBUTES, ..reply };
        assert!(!answers_zcl(request, report, &[0, 0, 0x29, 0x66, 8]));
        assert!(!answers_zcl(request, zcl::Header { command: READ_ATTRIBUTES_RSP, ..reply }, &[0]));
        assert!(!answers_zcl(request, zcl::Header { seq: 43, ..reply }, &[0]));
        assert!(!answers_zcl(request, zcl::Header { manufacturer: Some(4107), ..reply }, &[0]));
        assert!(answers_zcl(request, reply, &[0]));
        assert!(answers_zcl(request, reply, &[0x86, 14, 96]));
        let default = zcl::Header { command: DEFAULT_RSP, ..reply };
        assert!(!answers_zcl(request, default, &[READ_ATTRIBUTES, 0]));
        assert!(answers_zcl(request, default, &[WRITE_ATTRIBUTES, 0x86]));
        let scene = zcl::Header { frame_control: 1, command: 4, ..request };
        assert!(!answers_zcl(scene, reply, &[0]));
        assert!(answers_zcl(scene, zcl::Header { frame_control: 9, ..reply }, &[0]));
    }

    #[test]
    #[ignore = "run via the Zigbee2MQTT differential test harness"]
    fn catalog_differential_fixtures() -> Result<()> {
        #[derive(serde::Deserialize)]
        struct Fixture {
            name: String,
            model: String,
            manufacturer: Option<String>,
            cluster: u16,
            data: Vec<u8>,
            endpoint: Option<u8>,
            series: Option<String>,
            group: Option<u16>,
            topology: Option<Vec<Endpoint>>,
            application_version: Option<u8>,
            firmware: Option<String>,
            meter_factors: Option<[u16; 2]>,
            meter_override: Option<BTreeMap<u16, u32>>,
            isolated_inching_codec: Option<u8>,
            color_sync: Option<bool>,
        }
        let directory = std::path::PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
        devices::catalog::load_local(&directory)?;
        let input = std::io::BufReader::new(std::fs::File::open(directory.join("fixtures.json"))?);
        let fixtures: Vec<Fixture> = serde_json::from_reader(input)?;
        let mut results = Vec::with_capacity(fixtures.len());
        let mut series = BTreeMap::new();
        for fixture in fixtures {
            let mut device = fixture.series.as_ref().and_then(|key| series.remove(key))
                .unwrap_or_else(|| Device::new("00:12:4b:00:00:00:00:01".into(), 1));
            device.model = Some(fixture.model);
            device.manufacturer = fixture.manufacturer;
            if fixture.firmware.is_some() { device.firmware = fixture.firmware; }
            if let Some(topology) = fixture.topology { device.endpoints = topology; }
            if let Some(sync) = fixture.color_sync {
                device.options.insert("color_sync".into(),json!(sync));
            }
            if let Some(factors) = fixture.meter_override {
                for (attribute, value) in factors {
                    let key = devices::meter::factor_key(fixture.endpoint.unwrap_or(1), fixture.cluster, attribute);
                    device.metering_factors.insert(key, value);
                }
            } else if let Some(factors) = fixture.meter_factors {
                for attribute in factors {
                    let key = devices::meter::factor_key(fixture.endpoint.unwrap_or(1), fixture.cluster, attribute);
                    device.metering_factors.insert(key, 10);
                }
            }
            anyhow::ensure!(devices::definition(&device).is_some(), "missing profile for {}", fixture.name);
            let (header, body) = zcl::Header::parse(&fixture.data).context("invalid test ZCL frame")?;
            let mut action = None;
            // Separate codec unit vectors from real profile dispatch. The
            // unregistered cluster must still be ignored by the normal path.
            if let Some(channels) = fixture.isolated_inching_codec {
                anyhow::ensure!(fixture.cluster == 0xe000 && fixture.endpoint == Some(1) &&
                    channels == devices::catalog::tuya_switch_channels(&device) &&
                    devices::catalog::inching_channels(&device) == 0);
                let records = match header.command {
                    zcl::cmd::REPORT_ATTRIBUTES => zcl::parse_report(body),
                    zcl::cmd::READ_ATTRIBUTES_RSP => zcl::parse_read_response(body),
                    _ => bail!("unexpected inching command"),
                };
                let record = records.first().context("missing inching attribute")?;
                anyhow::ensure!(records.len() == 1 && record.id == 0xd003 && record.status == 0);
                let value = record.value.as_ref().and_then(Value::as_str)
                    .and_then(|s| tuya::inching_report(s, channels));
                results.push(json!({"inching_control_set":value}));
                continue;
            }
            if fixture.cluster == tuya::CLUSTER && header.command == tuya::cmd::MCU_VERSION_RESPONSE {
                device.application_version = fixture.application_version;
                apply_tuya_firmware_response(&mut device, fixture.endpoint.unwrap_or(1), body);
                results.push(json!({"firmware":device.firmware}));
                continue;
            } else if fixture.cluster == tuya::CLUSTER && tuya::cmd::carries_datapoints(header.command) {
                action = apply_tuya_report(&mut device, header.command, body);
            } else if header.command == zcl::cmd::REPORT_ATTRIBUTES {
                apply_zcl_records(&mut device, Some(fixture.endpoint.unwrap_or(1)), fixture.cluster, header.manufacturer, &zcl::parse_report(body));
            } else if header.command == zcl::cmd::READ_ATTRIBUTES_RSP && !header.cluster_specific() {
                apply_zcl_records(&mut device, Some(fixture.endpoint.unwrap_or(1)), fixture.cluster, header.manufacturer, &zcl::parse_read_response(body));
            } else if fixture.cluster == cluster::THERMOSTAT && header.cluster_specific() &&
                header.server_to_client() && header.command == crate::thermostat::GET_WEEKLY_SCHEDULE_RSP {
                let (days, day) = crate::thermostat::parse_get_rsp(body).context("invalid schedule response")?;
                let merged = crate::thermostat::merge(device.state.get("weekly_schedule"), &days, &day);
                device.state.insert("weekly_schedule".into(), merged);
            } else if fixture.cluster == cluster::IAS_ZONE && header.cluster_specific() && header.server_to_client() && header.command == 0 {
                apply_ias_notification(&mut device, fixture.endpoint.unwrap_or(1), body);
            } else if header.cluster_specific() {
                let (_, action, action_group, action_rate) = decode_action(&device, fixture.endpoint.unwrap_or(1), fixture.cluster, &header, body, fixture.group)
                    .with_context(|| format!("unknown remote command: {}", fixture.name))?;
                let mut result = json!({"action": action});
                if let Some(group) = action_group { result["action_group"] = json!(group); }
                if let Some(rate) = action_rate { result["action_rate"] = json!(rate); }
                results.push(result);
                continue;
            } else {
                bail!("unsupported fixture: {}", fixture.name);
            }
            if let Some(key) = fixture.series { series.insert(key, device.clone()); }
            let mut state = crate::mqtt::device_payload(&DeviceView {
                card: devices::card(&device),
                definition: devices::definition_info(&device),
                features: devices::feature_snapshot(&device),
                interviewing: false,
                ota_supported: false,
                waiting_for_wake: false,
                pending: Vec::new(),
                pending_reporting_reads: Vec::new(),
                reporting_fields: Vec::new(),
                measurement_poll_interval: None,
                offline: false,
                device,
            });
            if let Some(action) = action {
                state["action"] = json!(action);
            }
            results.push(state);
        }
        let mut output = std::io::BufWriter::new(std::fs::File::create(directory.join("results.json"))?);
        serde_json::to_writer(&mut output, &results)?;
        std::io::Write::flush(&mut output)?;
        Ok(())
    }

    #[tokio::test]
    #[ignore = "run via the Zigbee2MQTT differential test harness"]
    async fn catalog_outbound_fixtures() -> Result<()> {
        #[derive(serde::Deserialize)]
        struct IkeaRestore {
            state: BTreeMap<String, Json>,
            reporting: BTreeMap<String, reporting::ReportingIntervals>,
        }
        #[derive(serde::Deserialize)]
        struct Fixture {
            model: String,
            manufacturer: Option<String>,
            endpoint: u8,
            clusters: Vec<u16>,
            message: serde_json::Map<String, Json>,
            light: bool,
            channel: Option<String>,
            reporting: Option<BTreeMap<u16,u32>>,
            reporting_cluster: Option<u16>,
            firmware: Option<String>,
            initial_off: Option<bool>,
            group_id: Option<u16>,
            initial_brightness: Option<u8>,
            on_level: Option<u8>,
            transition_option: Option<f64>,
            web_brightness: Option<Json>,
            prior_message: Option<serde_json::Map<String, Json>>,
            philips_options: Option<BTreeMap<String, Json>>,
            philips_power_capabilities: Option<u16>,
            philips_effect_only: Option<bool>,
            initial_effect: Option<String>,
            initial_gradient: Option<Json>,
            color_range: Option<[u16;2]>,
            topology: Option<Vec<Endpoint>>,
            read_key: Option<String>,
            cached_meter_factors: Option<bool>,
            capture_mqtt: Option<bool>,
            ikea_restore: Option<IkeaRestore>,
            tuya_announce: Option<bool>,
            tuya_snapshot: Option<String>,
            tuya_relay_state: Option<bool>,
        }
        let directory = std::path::PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
        devices::catalog::load_local(&directory)?;
        let input = std::io::BufReader::new(std::fs::File::open(directory.join("outbound.json"))?);
        let fixtures: Vec<Fixture> = serde_json::from_reader(input)?;
        let mut results = Vec::new();
        for fixture in fixtures {
            let mut device = Device::new("00:12:4b:00:00:00:00:01".into(), 1);
            device.model = Some(fixture.model);
            device.firmware = fixture.firmware;
            if let Some([min,max]) = fixture.color_range {
                device.state.insert("color_temp_min".into(),json!(min));
                device.state.insert("color_temp_max".into(),json!(max));
            }
            device.manufacturer = fixture.manufacturer;
            if let Some(topology) = fixture.topology {
                device.endpoints = topology;
            } else {
                if fixture.endpoint != 1 && (fixture.channel.is_some() || device.model.as_deref() == Some("ZHUB-DIFF-ENDPOINT")) {
                    device.endpoints.push(Endpoint { id: 1, profile: HA_PROFILE, device_id: 0,
                        in_clusters: fixture.clusters.clone(), out_clusters: Vec::new() });
                }
                device.endpoints.push(Endpoint { id: fixture.endpoint, profile: HA_PROFILE,
                    device_id: 0, in_clusters: fixture.clusters, out_clusters: Vec::new() });
            }
            if let Some(colors) = fixture.initial_gradient {
                device.state.insert("gradient".into(), colors);
            }
            if let Some(state) = fixture.tuya_relay_state {
                let key = fixture.channel.as_ref().map(|channel| format!("state_{channel}")).unwrap_or_else(||"on".into());
                device.state.insert(key, json!(state));
            }
            let tuya_announce = fixture.tuya_announce == Some(true);
            let tuya_snapshot = fixture.tuya_snapshot.as_deref();
            if fixture.capture_mqtt == Some(true) || fixture.ikea_restore.is_some() || tuya_announce || tuya_snapshot.is_some() {
                device.options.extend(fixture.philips_options.unwrap_or_default());
                device.name = "Catalog fixture".into();
                device.interviewed = true;
                if let Some(scenario) = tuya_snapshot {
                    device.interviewed = scenario != "cold";
                    let features = devices::feature_snapshot(&device);
                    let mut keys = features.iter()
                        .filter(|feature| matches!(feature.source, Source::Tuya { .. }) && feature.key != "action")
                        .map(|feature| feature.key.as_str().to_owned())
                        .collect::<Vec<_>>();
                    anyhow::ensure!(!keys.is_empty(), "missing Tuya snapshot fields");
                    match scenario {
                        "cold" => keys.clear(),
                        "missing" => { keys.pop(); }
                        "complete" => {}
                        _ => bail!("unknown Tuya snapshot scenario"),
                    }
                    device.state.extend(keys.into_iter().map(|key| (key, json!(true))));
                }
                let is_ikea_restore = fixture.ikea_restore.is_some();
                if let Some(restore) = fixture.ikea_restore {
                    device.state.extend(restore.state);
                    device.active_reporting = restore.reporting;
                }
                let dir = directory.join(format!("mqtt-{}", results.len()));
                std::fs::create_dir_all(&dir)?;
                let options = Options {
                    device: "mock".into(), baudrate: 460_800, state_path: dir.join("state.json"),
                    channel: 11, tx_power: 0, sniff: false, flow_control: crate::radio::Flow::None,
                    logging: mock_logging(), ota: Default::default(), config_path: dir.join("zhub.toml"),
                    startup_overrides: Vec::new(), log_override: false, default_log_filter: "off".into(),
                };
                let ieee = device.ieee.clone();
                let saved = Persisted { devices: BTreeMap::from([(ieee.clone(), device)]), ..Persisted::default() };
                let hub = Hub::start(options, saved, mock_radio().await).await?;
                *hub.captured_zcl.lock().unwrap() = Some(Vec::new());
                let result = if tuya_announce {
                    hub.query_tuya_on_announce(&ieee);
                    Ok(())
                } else if tuya_snapshot.is_some() {
                    let device = hub.device(&ieee).context("missing Tuya snapshot fixture")?;
                    for (endpoint, command, body) in tuya_interview_commands(&device) {
                        if command == tuya::cmd::DATA_QUERY {
                            hub.queue_tuya_command(device.nwk, endpoint, command, body)?;
                        }
                    }
                    Ok(())
                } else if is_ikea_restore {
                    hub.restore_ikea_on_announce(&ieee);
                    // The real handler spawns a task. Captured reporting and writes have
                    // immediate replies and never wait on the radio.
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    Ok(())
                } else {
                    crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&ieee), fixture.message).await
                };
                let frames = hub.captured_zcl.lock().unwrap().take().unwrap().into_iter().map(|frame| {
                    assert!(!frame.group);
                    if is_ikea_restore {
                        assert!(matches!(frame.command, zcl::cmd::WRITE_ATTRIBUTES | zcl::cmd::CONFIGURE_REPORTING));
                    } else if !tuya_announce && tuya_snapshot.is_none() {
                        assert_eq!((frame.cluster, frame.manufacturer), (0xfc03, Some(0x100b)));
                    }
                    json!({"endpoint":frame.endpoint,"frame_type":u8::from(!is_ikea_restore),"cluster":frame.cluster,
                        "command":frame.command,"manufacturer":frame.manufacturer,"payload":frame.payload})
                }).collect::<Vec<_>>();
                results.push(match result {
                    Ok(()) => json!({"frames":frames}),
                    Err(error) => json!({"frames":frames,"rejected":true,"reason":format!("{error:#}")}),
                });
                continue;
            }
            let features = devices::features(&device);
            if fixture.cached_meter_factors.unwrap_or(false) {
                for feature in features.iter() {
                    if let Source::Attr { cluster, conv: devices::Conv::Meter { scale, .. }, .. } = feature.source
                        && let Some(endpoint) = feature.attribute_endpoint(&device, cluster)
                        && let Some(attributes) = scale.attributes()
                    {
                        for attribute in attributes {
                            device.metering_factors.insert(devices::meter::factor_key(endpoint, cluster, attribute), 10);
                        }
                    }
                }
            }
            let mut frames = Vec::new();
            let result: Result<()> = (|| {
                if let Some(key) = fixture.read_key {
                    match crate::mqtt::get_request(&key, Some((&device, &features))) {
                        crate::mqtt::GetRequest::StateOnly => bail!("state-only feature"),
                        crate::mqtt::GetRequest::Attributes(cluster, ids) => {
                            let endpoint = device.endpoint_with(cluster).context("missing GET endpoint")?;
                            frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":cluster,"command":zcl::cmd::READ_ATTRIBUTES,
                                "manufacturer":null,"payload":zcl::read_attributes_payload(&ids)}));
                        }
                        crate::mqtt::GetRequest::OptionalAttributes(cluster, ids, endpoint) => {
                            let endpoint = endpoint.or_else(|| device.endpoint_with(cluster)).context("missing GET endpoint")?;
                            for &id in ids {
                                frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":cluster,"command":zcl::cmd::READ_ATTRIBUTES,
                                    "manufacturer":null,"payload":zcl::read_attributes_payload(&[id])}));
                            }
                        }
                        crate::mqtt::GetRequest::PhilipsState => {
                            let cluster = devices::philips::HUE_EFFECT_CLUSTER;
                            let endpoint = device.endpoint_with(cluster).context("missing Philips2 endpoint")?;
                            frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":cluster,"command":zcl::cmd::READ_ATTRIBUTES,
                                "manufacturer":devices::philips::SIGNIFY,"payload":zcl::read_attributes_payload(&[2])}));
                        }
                        crate::mqtt::GetRequest::Feature(key) => match feature_read_plan(&device, &key)? {
                            FeatureRead::Attributes { endpoint, cluster, manufacturer, ids, count } => {
                                frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":cluster,"command":zcl::cmd::READ_ATTRIBUTES,
                                    "manufacturer":manufacturer,"payload":zcl::read_attributes_payload(&ids[..count])}));
                            }
                            FeatureRead::TuyaQuery(endpoint) => {
                                frames.push(json!({"endpoint":endpoint,"frame_type":1,"cluster":tuya::CLUSTER,"command":tuya::cmd::DATA_QUERY,
                                    "manufacturer":null,"payload":[]}));
                            }
                            FeatureRead::Cached => {}
                        },
                    }
                } else if fixture.philips_effect_only == Some(true) {
                    let (frame, _, _) = devices::philips::effect_message(&fixture.message)?.context("expected combined Hue effect")?;
                    frames.push(json!({"endpoint":fixture.endpoint,"frame_type":1,"cluster":frame.cluster,
                        "command":frame.command,"manufacturer":frame.manufacturer,"payload":frame.payload}));
                } else if let Some(capabilities) = fixture.philips_power_capabilities {
                    let color = device.endpoint_with(cluster::COLOR);
                    if let Some(endpoint) = color {
                        frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":cluster::COLOR,
                            "command":zcl::cmd::READ_ATTRIBUTES,"manufacturer":null,
                            "payload":zcl::read_attributes_payload(&[0x400a])}));
                    }
                    let plan = devices::philips::power_on(&fixture.message, color.is_some(),
                        if color.is_some() { capabilities } else { 0 })?;
                    for frame in plan.writes {
                        let endpoint = device.endpoint_with(frame.cluster).context("device has no Philips startup cluster")?;
                        frames.push(json!({"endpoint":endpoint,"frame_type":0,"cluster":frame.cluster,
                            "command":frame.command,"manufacturer":frame.manufacturer,"payload":frame.payload}));
                    }
                } else                 if let Some(options) = fixture.philips_options {
                    device.options.extend(options);
                    if let Some(effect) = fixture.initial_effect {
                        device.state.insert("effect".into(), json!(effect));
                    }
                    let range = fixture.color_range.map_or((None,None), |[min,max]| (Some(min.into()),Some(max.into())));
                    let native = devices::philips::atomic_light(&fixture.message, &device, range)?;
                    for frame in native.frames {
                        frames.push(json!({"endpoint":fixture.endpoint,"frame_type":1,"cluster":frame.cluster,
                            "command":frame.command,"manufacturer":frame.manufacturer,"payload":frame.payload}));
                    }
                } else                 if let Some(factors) = fixture.reporting {
                    let cluster = fixture.reporting_cluster.context("missing fixture reporting cluster")?;
                    for (attr, raw) in factors {
                        device.metering_factors.insert(devices::meter::factor_key(fixture.endpoint, cluster, attr), raw);
                    }
                    let mut configs = Vec::new();
                    for feature in features.iter() {
                        if let Source::Attr { cluster: attr_cluster, attr, ty, ref conv, report: Some(report), .. } = feature.source
                            && attr_cluster == cluster && (ty == types::FLOAT32 || matches!(conv, devices::Conv::Meter { .. }))
                        {
                            let change = devices::meter::report_change(&device, fixture.endpoint, cluster, ty, conv, report.change)
                                .context("unable to encode scaled reporting threshold")?;
                            configs.push(ReportConfig { attribute:attr, ty, min_interval:report.min, max_interval:report.max, reportable_change:change });
                        }
                    }
                    anyhow::ensure!(!configs.is_empty(), "missing reporting configuration");
                    frames.push(json!({"endpoint":fixture.endpoint,"frame_type":0,"cluster":cluster,
                        "command":zcl::cmd::CONFIGURE_REPORTING,"manufacturer":null,"payload":zcl::configure_reporting_payload(&configs)}));
                } else if fixture.light {
                    device.state.insert("on".into(), json!(!fixture.initial_off.unwrap_or(false)));
                    device.state.insert("level".into(), json!(fixture.initial_brightness.unwrap_or(100)));
                    if let Some(value) = fixture.on_level {
                        device.state.insert("on_level".into(), json!(value));
                    }
                    if let Some(value) = fixture.transition_option {
                        device.options.insert("transition".into(), json!(value));
                    }
                    let view = DeviceView {
                        card: devices::card(&device), definition: devices::definition_info(&device),
                        features: devices::feature_snapshot(&device), device: device.clone(),
                        interviewing: false, ota_supported: false, waiting_for_wake: false,
                        pending: Vec::new(), pending_reporting_reads: Vec::new(), reporting_fields: Vec::new(),
                        measurement_poll_interval: None, offline: false,
                    };
                    let mut target = crate::mqtt::light_target(&[&view], fixture.group_id.is_some()).context("fixture is not a light")?;
                    let message = match fixture.web_brightness {
                        Some(value) => crate::web::as_light_command("level", &value).context("missing Web UI adapter")?,
                        None => fixture.message,
                    };
                    let now = Instant::now();
                    let mut initial = crate::z2m_light::Memory::default();
                    if let Some(message) = fixture.prior_message.as_ref() {
                        let prior = crate::z2m_light::plan(message, &target, &initial);
                        initial = prior.memory;
                        for part in prior.parts.into_iter().collect::<Result<Vec<_>>>()? {
                            for (key, value) in part.state {
                                match key {
                                    "on" => target.on = value.as_bool(),
                                    "level" => target.brightness = value.as_f64(),
                                    _ => {}
                                }
                            }
                        }
                        for transition in prior.ikea.into_iter().flatten() {
                            initial.ikea_frozen_until = transition.after_success(now);
                        }
                    }
                    let plan = crate::z2m_light::plan(&message, &target, &initial);
                    anyhow::ensure!(plan.rest.is_empty(), "unexpected non-light fixture properties");
                    for (part, ikea) in plan.parts.into_iter().zip(plan.ikea) {
                        let mut steps = part?.steps;
                        if let Some(transition) = ikea {
                            if transition.needs_stop(initial.ikea_frozen_until, now) {
                                steps.splice(0..0, crate::z2m_light::ikea_stop().steps);
                            }
                            initial.ikea_frozen_until = transition.after_success(now);
                        }
                        for step in steps {
                            let record = match step {
                                crate::z2m_light::Step::Command { cluster, command, payload } => {
                                    let endpoint = if fixture.group_id.is_none() {
                                        Some(device.endpoint_with(cluster).context("missing endpoint")?)
                                    } else { None };
                                    let mut record = json!({"endpoint":endpoint,
                                        "frame_type":1,"cluster":cluster,"command":command,"manufacturer":null,"payload":payload});
                                    if let Some(id) = fixture.group_id { record["group"] = json!(id); }
                                    record
                                }
                                crate::z2m_light::Step::Read { cluster, attributes, .. } =>
                                    json!({"endpoint":device.endpoint_with(cluster).context("missing endpoint")?,
                                        "frame_type":0,"cluster":cluster,"command":0,"manufacturer":null,
                                        "payload":attributes.into_iter().flat_map(u16::to_le_bytes).collect::<Vec<_>>() }),
                            };
                            frames.push(record);
                        }
                    }
                } else {
                    for (key,value) in crate::mqtt::translate_rest(fixture.message, Some(&device)) {
                        let feature = features.iter().find(|feature| feature.key == key.as_str()).context("unknown feature")?;
                        let value = value?;
                        let (ep, frame_type, frame) = match feature.source {
                            Source::Attr { write: Write::TuyaCountdown, .. } => {
                                let value = feature.validate(&device, value)?;
                                let (ep, frame) = countdown_command(&device, feature, &value)?;
                                (ep, 1, frame)
                            }
                            Source::Attr { write: Write::OnOff, .. } if feature.endpoint.is_some() => {
                                let (ep, frame, _) = switch_command(&device, feature, value)?;
                                (ep, 1, frame)
                            }
                            Source::Attr { .. } => {
                                let value = feature.validate(&device, value)?;
                                let (ep, frame) = attribute_write_frame(&device, feature, &value)?;
                                (ep, 0, frame)
                            }
                            Source::Tuya { .. } => {
                                let (datapoint, _) = tuya_feature_write(&device, feature, value)?;
                                (tuya_endpoint(&device).context("missing Tuya endpoint")?, 1, CommandFrame {
                                    cluster:tuya::CLUSTER, manufacturer:None, command:tuya::cmd::DATA_REQUEST,
                                    payload:tuya::data_request(0, &[datapoint])[2..].to_vec(),
                                })
                            }
                            Source::Command(command) => {
                                let value = feature.validate(&device,value)?;
                                for frame in command.frames(&value)? {
                                    let ep = device.endpoint_with(frame.cluster).context("missing command endpoint")?;
                                    frames.push(json!({"endpoint":ep,"frame_type":1,"cluster":frame.cluster,
                                        "command":frame.command,"manufacturer":frame.manufacturer,"payload":frame.payload}));
                                }
                                continue;
                            }
                            Source::ThermostatSchedule => {
                                let Kind::WeeklySchedule { min, max, step, max_transitions } = feature.kind else {
                                    bail!("expected weekly schedule");
                                };
                                let limits = crate::thermostat::Limits { min, max, step, max_transitions: max_transitions.into() };
                                let week = crate::thermostat::parse_week(&value, limits)?;
                                let ep = device.endpoint_with(cluster::THERMOSTAT).context("missing thermostat")?;
                                for payload in crate::thermostat::set_payloads(&week) {
                                    frames.push(json!({"endpoint":ep,"frame_type":1,"cluster":cluster::THERMOSTAT,
                                        "command":crate::thermostat::SET_WEEKLY_SCHEDULE,"manufacturer":null,"payload":payload}));
                                }
                                continue;
                            }
                            _ => bail!("unsupported outbound fixture feature"),
                        };
                        frames.push(json!({"endpoint":ep,"frame_type":frame_type,"cluster":frame.cluster,"command":frame.command,
                            "manufacturer":frame.manufacturer,"payload":frame.payload}));
                    }
                }
                Ok(())
            })();
            results.push(match result {
                Ok(()) => json!({"frames":frames}),
                Err(error) => json!({"rejected":true,"reason":format!("{error:#}"),"frames":frames}),
            });
        }
        let mut output = std::io::BufWriter::new(std::fs::File::create(directory.join("outbound-results.json"))?);
        serde_json::to_writer(&mut output, &results)?;
        std::io::Write::flush(&mut output)?;
        Ok(())
    }

    #[tokio::test]
    async fn ias_confirmation_retries_a_pending_zone_and_stops_after_success() {
        let mut reads = 0;
        let confirmed = confirm_ias_enrollment(|| {
            reads += 1;
            std::future::ready(Ok(reads == 2))
        }).await.unwrap();
        assert!(confirmed);
        assert_eq!(reads, 2);
    }

    #[tokio::test]
    async fn ias_confirmation_is_bounded_and_stops_on_missing_reply() {
        let mut reads = 0;
        let confirmed = confirm_ias_enrollment(|| {
            reads += 1;
            std::future::ready(Ok(false))
        }).await.unwrap();
        assert!(!confirmed);
        assert_eq!(reads, 3);

        let mut reads = 0;
        let error = confirm_ias_enrollment(|| {
            reads += 1;
            std::future::ready(Err(NoReply.into()))
        }).await.unwrap_err();
        assert!(error.is::<NoReply>());
        assert_eq!(reads, 1);
    }

    #[test]
    fn ias_enrollment_requires_the_enrolled_flag_and_this_coordinator() {
        let coordinator = [0x12; 8];
        let state = |value| zcl::AttributeRecord { id: 0, status: 0, value: Some(Value::Uint(value)) };
        let address = |value: [u8; 8]| zcl::AttributeRecord {
            id: 0x0010, status: 0, value: Some(Value::Bytes(value.to_vec())),
        };
        assert!(ias_enrolled_here(&[address(coordinator), state(1)], &coordinator));
        assert!(!ias_enrolled_here(&[address([0x34; 8]), state(1)], &coordinator));
        assert!(!ias_enrolled_here(&[address(coordinator), state(0)], &coordinator));
        assert!(!ias_enrolled_here(&[state(1)], &coordinator));
    }

    #[test]
    fn reads_current_version_from_ota_query() {
        let query = [0, 0x0b, 0x10, 0x14, 0x01, 0x00, 0x2b, 0x00, 0x01];
        assert_eq!(crate::ota::Query::parse(&query).map(|query|query.current.version), Some(0x01002b00));
        assert_eq!(crate::ota::Query::parse(&query[..8]), None);
        let mut with_hardware = query.to_vec();
        with_hardware[0] = 1;
        assert_eq!(crate::ota::Query::parse(&with_hardware).map(|query|query.current.version), None);
        with_hardware.extend_from_slice(&[1, 0]);
        assert_eq!(crate::ota::Query::parse(&with_hardware).map(|query|query.current.version), Some(0x01002b00));
    }

    fn device_with(clusters: &[u16]) -> Device {
        let mut device = Device::new("00:17:88:01:02:03:04:05".into(), 0x1234);
        device.endpoints.push(Endpoint {
            id: 11,
            profile: HA_PROFILE,
            device_id: 0x010C,
            in_clusters: clusters.to_vec(),
            out_clusters: vec![],
        });
        device
    }

    #[test]
    fn completed_ota_refreshes_only_the_stale_firmware_label() {
        let mut device = Device::new("00:00:00:00:00:00:00:01".into(), 1);
        device.firmware = Some("1.4.4".into());
        device.ota_file_version = Some(5124);
        assert_eq!(invalidate_legacy_ota_firmware(&mut device), None);
        assert_eq!(device.firmware.as_deref(), Some("1.4.4"));

        device.ota_file_version = Some(5129);
        device.state.insert("update".into(), json!({
            "state": "idle", "installed_version": 5129, "latest_version": 5129,
        }));
        assert_eq!(invalidate_legacy_ota_firmware(&mut device), Some(5129));
        assert!(device.firmware.is_none());

        apply_zcl_records(&mut device, Some(1), cluster::BASIC, None, &[
            record(0x4000, Value::Str("1.4.9".into())),
        ]);
        assert_eq!(device.firmware.as_deref(), Some("1.4.9"));
        assert_eq!(invalidate_legacy_ota_firmware(&mut device), None);
    }

    fn record(id: u16, value: Value) -> zcl::AttributeRecord {
        zcl::AttributeRecord {
            id,
            status: zcl::STATUS_SUCCESS,
            value: Some(value),
        }
    }

    #[test]
    fn sonoff_sensor_precision_rounds_measurements_independently_without_increasing_precision() {
        for model in ["SNZB-02P", "SNZB-02D"] {
            let mut device = device_with(&[cluster::TEMPERATURE, cluster::HUMIDITY]);
            device.model = Some(model.into());
            device.options.insert("temperature_precision".into(), json!(1));
            device.options.insert("humidity_precision".into(), json!(0));

            apply_zcl_records(&mut device, None, cluster::TEMPERATURE, None, &[record(0, Value::Int(-125))]);
            apply_zcl_records(&mut device, None, cluster::HUMIDITY, None, &[record(0, Value::Uint(5725))]);
            assert_eq!(device.state["temperature"], json!(-1.2));
            assert_eq!(device.state["humidity"], json!(57.0));

            device.options.insert("humidity_precision".into(), json!(3));
            apply_zcl_records(&mut device, None, cluster::HUMIDITY, None, &[record(0, Value::Uint(5725))]);
            assert_eq!(device.state["humidity"], json!(57.25));
            device.options.remove("temperature_precision");
            apply_zcl_records(&mut device, None, cluster::TEMPERATURE, None, &[record(0, Value::Int(-125))]);
            assert_eq!(device.state["temperature"], json!(-1.25));
        }
    }

    #[test]
    fn applies_standard_sensor_attributes() {
        let mut device = device_with(&[0x0001, 0x0402, 0x0405, 0x0500]);
        apply_zcl_records(&mut device, None, cluster::TEMPERATURE, None, &[record(0, Value::Int(2153))]);
        apply_zcl_records(&mut device, None, cluster::HUMIDITY, None, &[record(0, Value::Uint(4512))]);
        apply_zcl_records(&mut device, None, cluster::POWER_CONFIG, None, &[record(0x0021, Value::Uint(200))]);
        apply_zcl_records(&mut device, None, cluster::IAS_ZONE, None, &[record(0x0002, Value::Uint(0x0009))]);
        assert_eq!(device.state["temperature"], json!(21.53));
        assert_eq!(device.state["humidity"], json!(45.12));
        assert_eq!(device.state["battery"], json!(100));
        assert_eq!(device.state["alarm"], json!(true));
        assert_eq!(device.state["battery_low"], json!(true));
    }

    #[test]
    fn countdown_uses_the_selected_channel_and_rejects_invalid_durations() {
        let mut device = device_with(&[cluster::ON_OFF]);
        let mut relay = device.endpoints[0].clone();
        relay.id = 2;
        device.endpoints.push(relay);
        let mut timer = devices::common::COUNTDOWN;
        timer.endpoint = Some(2);
        for seconds in [0, 1, 255, 256, 43200] {
            let value = timer.validate(&device, json!(seconds)).unwrap();
            let (ep, frame) = countdown_command(&device, &timer, &value).unwrap();
            assert_eq!((ep, frame.cluster, frame.command), (2, cluster::ON_OFF, 0x42));
            let [lo, hi] = (seconds as u16).to_le_bytes();
            assert_eq!(frame.payload, [0, lo, hi, lo, hi]);
        }
        for bad in [json!(0.5), json!(-1), json!(43201), json!("60"), Json::Null] {
            assert!(timer.validate(&device, bad).is_err());
        }
        timer.endpoint = Some(3);
        assert!(countdown_command(&device, &timer, &json!(60)).is_err());
    }

    #[test]
    fn tuya_countdown_reports_replace_the_requested_duration() {
        let mut device = device_with(&[cluster::ON_OFF]);
        device.model = Some("TS011F".into());
        device.manufacturer = Some("_TZ3210_yjm8rn3i".into());
        device.state.insert("countdown".into(), json!(90.0));
        apply_zcl_records(&mut device, None, cluster::ON_OFF, None, &[record(0x4001, Value::Uint(60))]);
        assert_eq!(device.state["countdown"], json!(60.0));
        apply_zcl_records(&mut device, None, cluster::ON_OFF, None, &[record(0x4001, Value::Uint(0))]);
        assert_eq!(device.state["countdown"], json!(0.0));
    }

    #[test]
    fn reporting_defaults_preserve_device_and_user_settings() {
        let mut device = device_with(&[1, 0x0402, 0x0405]);
        device.model = Some("SNZB-02P".into());
        let features = devices::features(&device);
        let intervals = |device: &Device| {
            let (_, reports) = interview_attributes(device, &features, &AttributeReads::new());
            let value = &reports[&(11, 0x0402, None)][0].1;
            (value.min_interval, value.max_interval, value.reportable_change)
        };
        assert_eq!(intervals(&device), (10,3600,100));
        let current = reporting::ReportingIntervals {
            minimum_report_interval:30, maximum_report_interval:1800, reportable_change:20,
        };
        device.active_reporting.insert("temperature".into(), current);
        assert_eq!(intervals(&device), (30,1800,20));
        device.reporting.insert("temperature".into(), reporting::ReportingIntervals {
            minimum_report_interval:60, ..current
        });
        assert_eq!(intervals(&device), (60,1800,20));
    }

    #[test]
    fn valve_reports_preserve_last_valid_state() {
        let mut d = device_with(&[cluster::THERMOSTAT]);
        d.model = Some("TRVZB".into());
        for (raw, heat) in [(8,true),(10,true),(0xffff,true),(0,false),(4,false),(97,false),(0x8001,true)] {
            apply_zcl_records(&mut d, Some(11), cluster::THERMOSTAT, None, &[record(41, Value::Uint(raw))]);
            assert_eq!(d.state["heating"], json!(heat));
        }
        for raw in [2150,-27316,-32768] {
            apply_zcl_records(&mut d, Some(11), cluster::THERMOSTAT, None, &[record(0, Value::Int(raw))]);
            assert_eq!(d.state["temperature"], json!(21.5));
        }
    }

    #[test]
    fn hue_wall_reinterview_preserves_all_switch_modes() {
        for model in ["RDM001", "9290030171", "RDM004"] {
            let mut device = device_with(&[cluster::BASIC, cluster::POWER_CONFIG]);
            device.model = Some(model.into());
            device.endpoints[0].id = 1;
            let features = devices::features(&device);
            for (raw, mode) in ["single_rocker", "single_push_button", "dual_rocker", "dual_push_button"].iter().enumerate() {
                apply_zcl_records(&mut device, Some(1), cluster::BASIC, Some(0x100b),
                    &[record(52, Value::Uint(raw as _))]);
                let (reads, reports) = interview_attributes(&device, &features, &AttributeReads::new());
                assert_eq!(reads[&(1, cluster::BASIC, Some(0x100b))], [52]);
                assert_eq!(device.state["device_mode"], json!(mode));
                let report = &reports[&(1, cluster::POWER_CONFIG, None)][0].1;
                assert_eq!((report.min_interval, report.max_interval, report.reportable_change), (3600,65000,0));
            }
        }
    }

    #[test]
    fn trv_and_wall_reports_use_the_same_restore_and_interview_defaults() {
        let mut device = device_with(&[cluster::THERMOSTAT, cluster::POWER_CONFIG]);
        device.model = Some("TRVZB".into());
        let features = devices::features(&device);
        let (_, reports) = interview_attributes(&device, &features, &AttributeReads::new());
        for (attr, minimum) in [(0,0),(28,10)] {
            let defaults = devices::Report { min: 7, max: 3600, change: 0 };
            let restored = reporting::commissioning_default(&device, cluster::THERMOSTAT, attr, defaults);
            let report = &reports[&(11, cluster::THERMOSTAT, None)].iter()
                .find(|(_, config)| config.attribute == attr).unwrap().1;
            assert_eq!((restored.min, report.min_interval), (minimum, minimum));
        }
    }

    #[test]
    fn manufacturer_attributes_need_their_code() {
        let mut device = device_with(&[0x0000, 0x0001]);
        device.model = Some("RDM001".into());
        // genBasic 0x0034 without Signify's code is some other attribute
        apply_zcl_records(&mut device, None, cluster::BASIC, None, &[record(0x0034, Value::Uint(2))]);
        assert_eq!(device.state.get("device_mode"), None);
        apply_zcl_records(&mut device, None, cluster::BASIC, Some(0x100B), &[record(0x0034, Value::Uint(2))]);
        assert_eq!(device.state["device_mode"], json!("dual_rocker"));
    }

    #[test]
    fn ignores_invalid_temperature() {
        let mut device = device_with(&[0x0402]);
        apply_zcl_records(&mut device, None, cluster::TEMPERATURE, None, &[record(0, Value::Int(-0x8000))]);
        assert!(!device.state.contains_key("temperature"));
    }

    #[test]
    fn learning_the_model_switches_to_its_definition() {
        let mut device = device_with(&[0x0000, 0x0001, 0x0006, 0x0201, 0xFC11]);
        let basic = [record(0x0004, Value::Str("SONOFF".into())), record(0x0005, Value::Str("TRVZB".into()))];
        apply_zcl_records(&mut device, None, cluster::BASIC, None, &basic);
        apply_zcl_records(&mut device, None, cluster::THERMOSTAT, None, &[record(0x0012, Value::Int(2150)), record(0x001C, Value::Uint(4))]);
        apply_zcl_records(&mut device, None, 0xFC11, None, &[record(0x0000, Value::Bool(true))]);
        assert_eq!(device.state["setpoint"], json!(21.5));
        assert_eq!(device.state["system_mode"], json!("heat"));
        assert_eq!(device.state["child_lock"], json!(true));
        // The On/Off cluster, absent from the definition, is no longer a feature
        apply_zcl_records(&mut device, None, cluster::ON_OFF, None, &[record(0, Value::Bool(true))]);
        assert!(!device.state.contains_key("on"));
    }

    #[test]
    fn applies_tuya_datapoints_and_reports_unknown_ones() {
        let mut device = device_with(&[0xEF00]);
        device.manufacturer = Some("_TZE200_g9a3awaj".into());
        let dps = [tuya::Datapoint::value(16, 225), tuya::Datapoint::bool(1, true), tuya::Datapoint::bool(99, true)];
        let unknown = apply_tuya_datapoints(&mut device, &dps);
        assert_eq!(device.state["setpoint"], json!(22.5));
        assert_eq!(device.state["system_mode"], json!("heat"));
        assert_eq!(unknown.iter().map(|d| d.id).collect::<Vec<_>>(), [99]);
    }

    #[tokio::test]
    async fn external_tuya_profiles_use_the_normal_read_and_write_paths() {
        let dir = std::env::temp_dir().join(format!("zhub-catalog-smoke-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("device-profiles.json"), include_bytes!("../tools/z2m-compiler/reference/legacy-tuya.json")).unwrap();
        assert_eq!(devices::catalog::load_local(&dir).unwrap(), Some(92));

        let mut sensor = device_with(&[tuya::CLUSTER]);
        sensor.model = Some("TS0601".into());
        sensor.manufacturer = Some("_TZE200_ysm4dsb1".into());
        let mut radar = sensor.clone();
        radar.manufacturer = Some("_TZE284_gnpflcoq".into());

        let payload = tuya::data_request(1, &[tuya::Datapoint::value(1, 215), tuya::Datapoint::value(2, 55)]);
        let reports = tuya::parse_datapoints(&payload);
        assert!(apply_tuya_datapoints(&mut sensor, &reports).is_empty());
        assert_eq!(sensor.state["temperature"], json!(21.5));
        assert_eq!(sensor.state["humidity"], json!(55.0));

        let payload = tuya::data_request(2, &[tuya::Datapoint::enumeration(1, 0), tuya::Datapoint::value(7, 247)]);
        let reports = tuya::parse_datapoints(&payload);
        assert!(apply_tuya_datapoints(&mut radar, &reports).is_empty());
        assert_eq!(radar.state["presence"], json!(true));
        assert_eq!(radar.state["temperature"], json!(24.7));

        for (device, key, requested, bytes) in [
            (sensor, "temperature_unit", json!("fahrenheit"), vec![0, 7, 9, 2, 0, 4, 0, 0, 0, 1]),
            (radar.clone(), "sensitivity", json!("high"), vec![0, 7, 9, 4, 0, 1, 2]),
        ] {
            let feature = devices::features(&device).into_iter().find(|f| f.key == key).unwrap();
            let value = feature.validate(&device, requested).unwrap();
            let Source::Tuya { dp, dp_type, .. } = feature.source else { panic!("{key} is not Tuya") };
            let command = tuya_datapoint(dp, dp_type, feature.encode(&value).unwrap()).unwrap();
            assert_eq!(tuya::data_request(7, &[command]), bytes);
        }

        radar.manufacturer = Some("_TZE284_unknown".into());
        assert!(devices::definition(&radar).is_none());
        radar.manufacturer = Some("_TZE284_gnpflcoq".into());
        radar.model = Some("TS011F".into());
        assert!(devices::definition(&radar).is_none());

        for manufacturer in [
            "_TZE200_yjjdcqsq", "_TZE284_9yapgbuv", "_TZE200_9yapgbuv", "_TZE200_utkemkbs",
            "_TZE204_utkemkbs", "_TZE284_utkemkbs", "_TZE204_9yapgbuv", "_TZE204_upagmta9",
            "_TZE200_cirvgep4", "_TZE204_d7lpruvi", "_TZE200_upagmta9", "_TZE204_yjjdcqsq",
            "_TZE204_jygvp6fk", "_TZE204_cirvgep4", "_TZE284_yjjdcqsq", "_TZE200_d7lpruvi",
            "_TZE284_hdyjyqjm", "_TZE284_d7lpruvi", "_TZE284_upagmta9", "_TZE204_ksz749x8",
            "_TZE204_1wnh8bqp", "_TZE284_1wnh8bqp", "_TZE284_ksz749x8", "_TZE204_kwi6bbk4",
        ] {
            let mut device = device_with(&[tuya::CLUSTER]);
            device.model = Some("TS0601".into());
            device.manufacturer = Some(manufacturer.into());
            let reports = [
                tuya::Datapoint::value(1, -37),
                tuya::Datapoint::value(2, 55),
                tuya::Datapoint::value(3, 1),
                tuya::Datapoint::enumeration(9, 0),
            ];
            assert!(apply_tuya_datapoints(&mut device, &reports).is_empty());
            assert_eq!(device.state["temperature"], json!(-3.7));
            assert_eq!(device.state["humidity"], json!(55.0));
            assert_eq!(device.state["battery_state"], json!("medium"));
            assert_eq!(device.state["temperature_unit"], json!("celsius"));
            let profile = devices::definition(&device).unwrap();
            assert!(!profile.tuya_time_since_2000);
            assert!(devices::catalog::query_on_announce(&device));
            assert_tuya_catalog_write(&device, "temperature_unit", json!("fahrenheit"), tuya::Datapoint::enumeration(9, 1));
        }

        let mut device = device_with(&[tuya::CLUSTER]);
        device.model = Some("TS0601".into());
        device.manufacturer = Some("_TZE200_nvups4nh".into());
        let reports = [
            tuya::Datapoint::bool(1, false),
            tuya::Datapoint::value(2, 88),
            tuya::Datapoint::value(7, 234),
            tuya::Datapoint::value(8, 51),
        ];
        assert!(apply_tuya_datapoints(&mut device, &reports).is_empty());
        assert_eq!(device.state["contact"], json!(true));
        assert_eq!(device.state["battery"], json!(88.0));
        assert_eq!(device.state["temperature"], json!(23.4));
        assert_eq!(device.state["humidity"], json!(51.0));
        assert!(devices::features(&device).iter().all(|feature| feature.access == devices::Access::Read));

        for manufacturer in [
            "_TZE200_myd45weu", "_TZE284_myd45weu", "_TZE284_oitavov2", "_TZE200_ga1maeof",
            "_TZE200_2se8efxh", "_TZE284_2nhqasjh", "_TZE284_2se8efxh", "_TZE200_9cqcpkgb",
        ] {
            device.state.clear();
            device.manufacturer = Some(manufacturer.into());
            let reports = [
                tuya::Datapoint::value(3, 42),
                tuya::Datapoint::value(5, 23),
                tuya::Datapoint::value(9, 0),
                tuya::Datapoint::value(14, 2),
                tuya::Datapoint::value(15, 91),
            ];
            assert!(apply_tuya_datapoints(&mut device, &reports).is_empty());
            assert_eq!(device.state["soil_moisture"], json!(42.0));
            assert_eq!(device.state["temperature"], json!(23.0));
            assert_eq!(device.state["temperature_unit"], json!("celsius"));
            assert_eq!(device.state["battery_state"], json!("high"));
            assert_eq!(device.state["battery"], json!(91.0));
            assert_tuya_catalog_write(&device, "temperature_unit", json!("fahrenheit"), tuya::Datapoint::value(9, 1));
        }

        device.model = Some("TS0201".into());
        for (manufacturer, model) in [("_TZE200_iq4ygaai", "THS317-ET-TY"), ("_TZE200_01fvxamo", "THS317-ET-EY")] {
            device.state.clear();
            device.manufacturer = Some(manufacturer.into());
            assert_eq!(devices::default_name(&device).as_deref(), Some(model));
            let reports = [tuya::Datapoint::value(1, -37), tuya::Datapoint::value(4, 91)];
            assert!(apply_tuya_datapoints(&mut device, &reports).is_empty());
            assert_eq!(device.state["temperature"], json!(-3.7));
            assert_eq!(device.state["battery"], json!(91.0));
            assert!(devices::features(&device).iter().all(|feature| feature.access == devices::Access::Read));
        }

        device.state.clear();
        device.model = Some("TS0601".into());
        device.manufacturer = Some("_TZE204_hiith90n".into());
        assert_eq!(devices::card(&device), Card::Outlet);
        assert!(apply_tuya_datapoints(&mut device, &[tuya::Datapoint::bool(16, true)]).is_empty());
        assert_eq!(device.state["on"], json!(true));
        assert_tuya_catalog_write(&device, "on", json!(false), tuya::Datapoint::bool(16, false));
        assert!(!devices::catalog::query_on_announce(&device));
        let catalog: Json = serde_json::from_slice(include_bytes!("../tools/z2m-compiler/reference/legacy-tuya.json")).unwrap();
        let mut tested_relays = 0;
        for profile in catalog["profiles"].as_array().unwrap().iter().filter(|p|
            p.get("tuya_endpoint").is_some() && p["features"][0]["key"] == "state_l1"
                && p["features"].as_array().unwrap().iter().all(|f| f["key"].as_str().unwrap().starts_with("state_l")))
        {
            let manufacturer = profile["manufacturer"].as_str().unwrap();
            let count = profile["features"].as_array().unwrap().len();
            assert!([2, 3, 4, 5, 8, 10, 12].contains(&count));
            device.state.clear();
            device.manufacturer = Some(manufacturer.into());
            assert_eq!(devices::features(&device).len(), count);
            assert_eq!(devices::catalog::tuya_endpoint(&device), Some(1));
            for (index, feature) in devices::features(&device).into_iter().enumerate() {
                assert_eq!(feature.key.as_str(), format!("state_l{}", index + 1));
                let dp = if index < 6 { index as u8 + 1 } else { index as u8 - 6 + 0x65 };
                let on = index % 2 == 0;
                assert!(apply_tuya_datapoints(&mut device, &[tuya::Datapoint::bool(dp, on)]).is_empty());
                assert_eq!(device.state[feature.key.as_str()], json!(on));
                assert_tuya_catalog_write(&device, feature.key.as_str(), json!(!on), tuya::Datapoint::bool(dp, !on));
            }
            assert_eq!(device.state.len(), count);
            tested_relays += 1;
        }
        assert_eq!(tested_relays, 32);
        check_timed_relay_profiles();

        for (manufacturer, name, pro) in [
            ("_TZE284_pzm3wab5", "ZX24", false),
            ("_TZE284_twybxdzl", "ZF24", false),
            ("_TZE284_hgeqeyuv", "ZT24", false),
            ("_TZE28C1000000_twybxdzl", "ZF24", false),
            ("_TZE28C1000000_hgeqeyuv", "ZT24", false),
            ("_TZE28C1000000_pzm3wab5", "ZX24", false),
            ("_TZE28C1000000_vosmoqsg", "ZF24Pro", true),
            ("_TZE28C1000000_ewn672ef", "ZT24Pro", true),
        ] {
            device.state.clear();
            device.manufacturer = Some(manufacturer.into());
            assert_eq!(devices::default_name(&device).as_deref(), Some(name));
            assert_eq!(devices::card(&device), Card::Sensor);
            assert_eq!(devices::features(&device).len(), if pro { 17 } else { 13 });
            let reports = [
                tuya::Datapoint::enumeration(1, 1),
                tuya::Datapoint::value(9, 247),
                tuya::Datapoint::value(102, 350),
                tuya::Datapoint::bool(104, true),
            ];
            let bytes = tuya::data_request(1, &reports);
            assert!(apply_tuya_datapoints(&mut device, &tuya::parse_datapoints(&bytes)).is_empty());
            assert_eq!(device.state["presence"], json!(true));
            assert_eq!(device.state["distance"], json!(2.47));
            assert_eq!(device.state["illuminance"], json!(350.0));
            assert_eq!(device.state["state"], json!(true));
            assert!(apply_tuya_datapoints(&mut device, &[tuya::Datapoint::enumeration(1, 0)]).is_empty());
            assert_eq!(device.state["presence"], json!(false));
            assert_tuya_catalog_write(&device, "detection_distance_max", json!(2.25), tuya::Datapoint::value(4, 225));
            assert_tuya_catalog_write(&device, "presence_timeout", json!(600), tuya::Datapoint::value(101, 600));
            for (dp, key) in [(104, "state"), (105, "living_room"), (106, "bedroom"),
                (107, "bathroom"), (108, "sleep"), (109, "radar_switch")] {
                assert_tuya_catalog_write(&device, key, json!(true), tuya::Datapoint::bool(dp, true));
            }
            let range = devices::features(&device).into_iter().find(|f| f.key == "detection_distance_max").unwrap();
            assert!(range.validate(&device, json!(12)).is_err());
            if pro {
                let reports = [tuya::Datapoint::value(22, -37), tuya::Datapoint::value(23, 43)];
                assert!(apply_tuya_datapoints(&mut device, &reports).is_empty());
                assert_eq!(device.state["temperature"], json!(-3.7));
                assert_eq!(device.state["humidity"], json!(43.0));
                assert_tuya_catalog_write(&device, "temperature_correction", json!(-1.5), tuya::Datapoint::value(110, -15));
                assert_tuya_catalog_write(&device, "humidity_correction", json!(-10), tuya::Datapoint::value(111, -10));
            }
        }
        check_environment_profiles();
        simulate_tuya_announce(&dir).await;
        std::fs::remove_dir_all(dir).unwrap();
    }

    fn check_timed_relay_profiles() {
        let mut device = device_with(&[tuya::CLUSTER]);
        device.model = Some("TS0601".into());
        for (manufacturer, channels, first_timer, power_by_channel) in [
            ("_TZE28C1000000_f5efvtbv", 4, 7, true),
            ("_TZE204_m9dzckna", 4, 7, true),
            ("_TZE204_adlblwab", 8, 9, false),
            ("_TZE284_adlblwab", 8, 9, false),
        ] {
            device.manufacturer = Some(manufacturer.into());
            device.state.clear();
            assert_eq!(devices::catalog::tuya_endpoint(&device), Some(1));
            assert_eq!(devices::features(&device).len(), if power_by_channel { 12 } else { 17 });
            for channel in 1..=channels {
                let state = format!("state_l{channel}");
                let timer = format!("countdown_l{channel}");
                let dp = first_timer + channel - 1;
                let report = [
                    tuya::Datapoint::bool(channel, true),
                    tuya::Datapoint::value(dp, i32::from(channel) * 10),
                ];
                assert!(apply_tuya_datapoints(&mut device, &report).is_empty());
                assert_eq!(device.state[&state], json!(true));
                assert_eq!(device.state[&timer], json!(f64::from(channel) * 10.0));
                assert_tuya_catalog_write(&device, &state, json!(false), tuya::Datapoint::bool(channel, false));
                assert_tuya_catalog_write(&device, &timer, json!(43200), tuya::Datapoint::value(dp, 43200));
                let end = [tuya::Datapoint::bool(channel, false), tuya::Datapoint::value(dp, 0)];
                assert!(apply_tuya_datapoints(&mut device, &end).is_empty());
                assert_eq!(device.state[&state], json!(false));
                assert_eq!(device.state[&timer], json!(0.0));
                if power_by_channel {
                    let option = format!("power_on_behavior_l{channel}");
                    let dp = 13 + channel;
                    assert!(apply_tuya_datapoints(&mut device, &[tuya::Datapoint::value(dp, 0)]).is_empty());
                    assert_eq!(device.state[&option], json!("off"));
                    assert_tuya_catalog_write(&device, &option, json!("previous"), tuya::Datapoint::value(dp, 2));
                }
            }
            if !power_by_channel {
                assert!(apply_tuya_datapoints(&mut device, &[tuya::Datapoint::enumeration(27, 2)]).is_empty());
                assert_eq!(device.state["power_on_behavior"], json!("previous"));
                assert_tuya_catalog_write(&device, "power_on_behavior", json!("on"), tuya::Datapoint::enumeration(27, 1));
            }
        }
    }

    fn check_environment_profiles() {
        let mut device = device_with(&[tuya::CLUSTER]);
        for (manufacturer, name, reports, expected) in [
            ("_TZE284_rjjsib2d", "ZSN-03P", vec![
                tuya::Datapoint::value(1, 213), tuya::Datapoint::value(2, 48),
                tuya::Datapoint::value(3, 1), tuya::Datapoint::enumeration(9, 0),
            ], json!({"temperature": 21.3, "humidity": 48.0, "battery_state": "medium", "temperature_unit": "celsius"})),
            ("_TZE200_rbbx5mfq", "TS0601_illuminance_temperature_humidity_sensor_2", vec![
                tuya::Datapoint::value(2, 300), tuya::Datapoint::value(6, -37), tuya::Datapoint::value(7, 624),
            ], json!({"illuminance": 300.0, "temperature": -3.7, "humidity": 62.4})),
            ("_TZE204_rbbx5mfq", "TS0601_illuminance_temperature_humidity_sensor_2", vec![
                tuya::Datapoint::value(2, 301), tuya::Datapoint::value(6, 217), tuya::Datapoint::value(7, 626),
            ], json!({"illuminance": 301.0, "temperature": 21.7, "humidity": 62.6})),
            ("_TZE204_sxm7l9xa", "ZY-M100-S_1", vec![
                tuya::Datapoint::enumeration(105, 1), tuya::Datapoint::value(109, 185), tuya::Datapoint::value(110, 5),
            ], json!({"presence": true, "target_distance": 1.85, "fading_time": 0.5})),
            ("_TZE204_e5m9c5hl", "WZ-M100-W", vec![
                tuya::Datapoint::enumeration(105, 0), tuya::Datapoint::value(104, 70), tuya::Datapoint::value(107, 950),
            ], json!({"presence": false, "illuminance": 70.0, "maximum_range": 9.5})),
            ("_TZE204_laokfqwu", "WZ-M100", vec![
                tuya::Datapoint::enumeration(1, 1), tuya::Datapoint::value(9, 185), tuya::Datapoint::value(105, 12),
            ], json!({"presence": true, "target_distance": 1.85, "detection_delay": 1.2})),
            ("_TZE284_d4h8j2n6", "ZP-301Z", vec![
                tuya::Datapoint::enumeration(1, 1), tuya::Datapoint::value(14, 88), tuya::Datapoint::value(20, 60),
            ], json!({"presence": true, "battery_value": 88.0, "illuminance": 60.0})),
            ("B3876M9", "ZP-301Z", vec![
                tuya::Datapoint::enumeration(1, 0), tuya::Datapoint::value(14, 87), tuya::Datapoint::value(100, 40),
            ], json!({"presence": false, "battery_value": 87.0, "brightness_value": 40.0})),
            ("_TZE284_8se38w3c", "TZ-ZT01_GA4", vec![
                tuya::Datapoint::value(1, 210), tuya::Datapoint::value(38, -193), tuya::Datapoint::value(2, 45),
            ], json!({"temperature": 21.0, "temperature_probe": -19.3, "humidity": 45.0})),
            ("_TZE2841000000_8se38w3c", "TZ-ZT01_GA4", vec![
                tuya::Datapoint::value(38, -161), tuya::Datapoint::value(3, 0),
            ], json!({"temperature_probe": -16.1, "battery_state": "low"})),
        ] {
            device.model = Some(if name == "ZP-301Z" { "ZP-301Z" } else { "TS0601" }.into());
            device.manufacturer = Some(manufacturer.into());
            device.state.clear();
            assert_eq!(devices::default_name(&device).as_deref(), Some(name));
            assert_eq!(devices::card(&device), Card::Sensor);
            let payload = tuya::data_request(2, &reports);
            assert!(apply_tuya_datapoints(&mut device, &tuya::parse_datapoints(&payload)).is_empty());
            assert_eq!(json!(device.state), expected);
        }
        for (model, manufacturer, key, requested, dp, raw) in [
            ("TS0601", "_TZE284_rjjsib2d", "temperature_calibration", -1.7, 23, -17),
            ("TS0601", "_TZE284_rjjsib2d", "humidity_calibration", -3.0, 24, -3),
            ("TS0601", "_TZE204_sxm7l9xa", "fading_time", 0.5, 110, 5),
            ("TS0601", "_TZE204_sxm7l9xa", "fading_time", 8.5, 110, 85),
            ("TS0601", "_TZE204_sxm7l9xa", "fading_time", 1500.0, 110, 15000),
            ("TS0601", "_TZE204_e5m9c5hl", "maximum_range", 9.5, 107, 950),
            ("TS0601", "_TZE204_e5m9c5hl", "minimum_range", 0.15, 108, 15),
            ("TS0601", "_TZE204_laokfqwu", "detection_delay", 1.2, 105, 12),
            ("ZP-301Z", "B3876M9", "detection_cycle", 35.0, 104, 35),
            ("ZP-301Z", "_TZE284_d4h8j2n6", "brightness_value", 60.0, 100, 60),
        ] {
            device.model = Some(model.into());
            device.manufacturer = Some(manufacturer.into());
            assert_tuya_catalog_write(&device, key, json!(requested), tuya::Datapoint::value(dp, raw));
        }
    }

    fn mock_logging() -> Arc<crate::logging::Logging> {
        static LOGGER: std::sync::OnceLock<Arc<crate::logging::Logging>> = std::sync::OnceLock::new();
        LOGGER.get_or_init(|| crate::logging::Logging::init("off", false, None).unwrap()).clone()
    }

    async fn mock_radio() -> crate::radio::Radio {
        use embedded_io_adapters::tokio_1::FromTokio;
        use tokio::io::{AsyncReadExt, AsyncWriteExt, duplex};
        use ziggurat_spinel::{hdlc_escape_into, hdlc_unescape_into};

        let (mut mock, transport) = duplex(4096);
        tokio::spawn(async move {
            let mut received = Vec::new();
            let mut frame = Vec::new();
            while let Ok(byte) = mock.read_u8().await {
                if byte != 0x7e {
                    received.push(byte);
                    continue;
                }
                let decoded = hdlc_unescape_into(&received, &mut frame);
                received.clear();
                if decoded.is_err() {
                    continue;
                }
                let response = match frame.as_slice() {
                    [_, 1, ..] => vec![0x80, 6, 0, 112],
                    [head, 2, 8] => vec![*head, 6, 8, 0, 1, 2, 3, 4, 5, 6, 7],
                    [head, 2, 2] => [vec![*head, 6, 2], b"mock RCP\0".to_vec()].concat(),
                    [head, 3, 113, ..] => vec![*head, 6, 0, 0],
                    [head, cmd, property @ ..] => {
                        let reply_cmd = match cmd { 4 => 7, 5 => 8, _ => 6 };
                        [vec![*head, reply_cmd], property.to_vec()].concat()
                    }
                    _ => continue,
                };
                let mut wire = vec![0x7e];
                hdlc_escape_into(&response, &mut wire);
                wire.push(0x7e);
                if mock.write_all(&wire).await.is_err() {
                    break;
                }
            }
        });
        let phy = Arc::new(RcpPhy::new());
        let link = phy.clone();
        let (read, write) = tokio::io::split(transport);
        tokio::spawn(async move { link.run_link(FromTokio::new(read), FromTokio::new(write)).await });
        let ieee = phy.hw_address().await.unwrap();

        crate::radio::Radio { phy, ieee }
    }

    #[tokio::test]
    async fn legacy_zigbee_network_survives_restart_with_durable_counter_reservations() -> Result<()> {
        let suffix = u64::from_le_bytes(store::random_bytes());
        let dir = std::env::temp_dir().join(format!("zhub-network-restart-{suffix:016x}"));
        let path = dir.join("state.json");
        let options = || Options {
            device: "mock".into(),
            baudrate: 460_800,
            state_path: path.clone(),
            channel: 11,
            tx_power: 0,
            sniff: false,
            flow_control: crate::radio::Flow::None,
            logging: mock_logging(),
            ota: Default::default(),
            config_path: dir.join("zhub.toml"),
            startup_overrides: Vec::new(),
            log_override: false,
            default_log_filter: "off".into(),
        };

        let mut initial_radio = Some(mock_radio().await);
        let mut sensor = device_with(&[cluster::TEMPERATURE]);
        sensor.router = false;
        sensor.rx_on_when_idle = false;
        sensor.interviewed = true;
        let sensor_ieee = parse_eui64(&sensor.ieee)?;
        let mut network = store::new_network(&initial_radio.as_ref().unwrap().ieee, 20, -7);
        network.nwk_frame_counter = 12_000;
        network.aps_frame_counter = 10_000;
        let link_key = ziggurat_driver::ziggurat_ieee_802154::types::Key([0xab; 16]);
        let group = store::Group {
            id: 8, name: "Existing group".into(), members: Vec::new(), matter: true,
        };
        let device_name = sensor.ieee.clone();
        let mut legacy = json!(Persisted {
            network: Some(network.clone()),
            devices: BTreeMap::from([(device_name.clone(), sensor.clone())]),
            groups: vec![group.clone()],
            matter_endpoints: BTreeMap::from([(device_name.clone(), 42)]),
            link_keys: vec![store::LinkKey {
                ieee: device_name.clone(),
                key: store::key_to_string(&link_key),
                rx_counter: 21,
            }],
            children: vec![store::Child {
                ieee: device_name.clone(),
                nwk: sensor.nwk,
                rx_on_when_idle: false,
                router: false,
                timeout_seconds: None,
            }],
            ..Default::default()
        });
        legacy["network"].as_object_mut().unwrap().remove("counter_reservations");
        std::fs::create_dir_all(&dir)?;
        std::fs::write(&path, serde_json::to_vec(&legacy)?)?;

        let mut previous_nwk = network.nwk_frame_counter;
        let mut previous_aps = network.aps_frame_counter;
        for boot in 0..2 {
            let radio = match initial_radio.take() {
                Some(radio) => radio,
                None => mock_radio().await,
            };
            let hub = Hub::start(options(), Persisted::load(&path)?, radio).await?;
            let emitted_counter = hub.stack.next_nwk_frame_counter().await;
            let state = Persisted::load(&path)?;
            let saved_network = state.network.as_ref().unwrap();
            assert!(saved_network.counter_reservations);
            assert_eq!(saved_network.network_key, network.network_key);
            assert_eq!(saved_network.ieee, network.ieee);
            assert_eq!(saved_network.pan_id, network.pan_id);
            assert_eq!(saved_network.extended_pan_id, network.extended_pan_id);
            assert_eq!(saved_network.channel, 20);
            assert!(emitted_counter >= previous_nwk + if boot == 0 { 1_000 } else { 0 });
            assert!(saved_network.nwk_frame_counter > emitted_counter);
            assert!(saved_network.aps_frame_counter > previous_aps);
            assert_eq!(state.groups, vec![group.clone()]);
            assert_eq!(state.matter_endpoints[&device_name], 42);
            assert!(state.devices[&device_name].interviewed);
            {
                let core = hub.stack.state.core.lock();
                assert_eq!(core.nib.address_map.nwk_for(sensor_ieee), Some(Nwk(sensor.nwk)));
                assert!(core.nib.neighbors.entries().any(|child|
                    child.extended_address == sensor_ieee && child.is_child() && !child.rx_on_when_idle
                ));
                assert_eq!(core.aib.aps_security.stored_link_key(sensor_ieee, |_| panic!("missing restored device key")), Some(link_key.clone()));
                assert_eq!(core.aib.aps_security.incoming_frame_counter(sensor_ieee), Some(21));
            }
            previous_nwk = saved_network.nwk_frame_counter;
            previous_aps = saved_network.aps_frame_counter;
            hub.stop_stack().await;
        }

        std::fs::remove_dir_all(dir)?;
        Ok(())
    }

    #[tokio::test]
    async fn light_entry_points_emit_the_expected_zcl_frames() -> Result<()> {
        let directory = std::env::temp_dir().join(format!("zhub-light-transport-{}", std::process::id()));
        std::fs::create_dir_all(&directory)?;
        let mut lamp = device_with(&[cluster::ON_OFF, cluster::LEVEL, cluster::COLOR]);
        lamp.name = "Parity test lamp".into();
        lamp.interviewed = true;
        lamp.state.extend([("on".into(), json!(false)), ("level".into(), json!(92))]);
        lamp.options.insert("transition".into(), json!(2.25));
        let group = store::Group { id: 29, name: "Parity test group".into(), matter: true,
            members: vec![store::GroupMember { ieee: lamp.ieee.clone(), ep: 11 }] };
        let mut startup_lamp = lamp.clone();
        startup_lamp.ieee = "00:17:88:01:02:03:04:06".into();
        startup_lamp.nwk = 0x1235;
        startup_lamp.name = "Startup temperature fixture".into();
        startup_lamp.model = Some("LTA009".into());
        startup_lamp.manufacturer = Some("Signify Netherlands B.V.".into());
        startup_lamp.state.extend([("color_temp_min".into(),json!(200)),("color_temp_max".into(),json!(400))]);
        let saved = Persisted { devices: BTreeMap::from([
            (lamp.ieee.clone(), lamp.clone()), (startup_lamp.ieee.clone(), startup_lamp.clone()),
        ]), groups: vec![group], ..Persisted::default() };
        let opts = Options {
            device: "mock".into(), baudrate: 460_800, state_path: directory.join("state.json"),
            channel: 11, tx_power: 0, sniff: false, flow_control: crate::radio::Flow::None,
            logging: mock_logging(),
            ota: Default::default(), config_path: directory.join("zhub.toml"),
            startup_overrides: Vec::new(), log_override: false, default_log_filter: "off".into(),
        };
        let hub = Hub::start(opts, saved, mock_radio().await).await?;
        *hub.captured_zcl.lock().unwrap() = Some(Vec::new());
        let mqtt = |message: Json| {
            let hub = &hub;
            let name = &lamp.name;
            async move { crate::mqtt::apply(hub, name, message.as_object().unwrap().clone()).await }
        };
        mqtt(json!({"state": "ON","brightness": 120,"color_temp": 250,"transition": 1.25})).await?;
        crate::web::test_set_feature(hub.clone(), &lamp.ieee, "level", json!(0)).await?;
        crate::web::test_set_feature(hub.clone(), &lamp.ieee, "color_temp", json!("coolest")).await?;
        crate::mqtt::apply(&hub, "Parity test group", json!({"brightness":1}).as_object().unwrap().clone()).await?;
        assert!(mqtt(json!({"brightness": 151,"transition": 7000})).await.is_err());
        let expected = |group, cluster, command, payload| CapturedZcl {
            group, address: if group { 29 } else { lamp.nwk },
            endpoint: (!group).then_some(11), cluster, command, manufacturer:None, payload,
        };
        let frames = hub.captured_zcl.lock().unwrap().as_mut().map(std::mem::take).unwrap();
        assert_eq!(frames, [
            expected(false, cluster::LEVEL, 4, vec![120, 12, 0, 0, 0]),
            expected(false, cluster::COLOR, 10, vec![250, 0, 12, 0, 0, 0]),
            expected(false, cluster::LEVEL, 4, vec![0, 22, 0, 0, 0]),
            expected(false, cluster::COLOR, 10, vec![153, 0, 22, 0, 0, 0]),
            expected(true, cluster::LEVEL, 4, vec![1, 0, 0, 0, 0]),
        ]);
        #[cfg(feature = "matter")]
        {
            crate::matter::test_move_to_level(hub.clone(), &lamp.ieee).await;
            let frames = hub.captured_zcl.lock().unwrap().take().unwrap();
            assert_eq!(frames, [
                expected(false, cluster::LEVEL, 0, vec![71, 42, 0, 1, 0]),
                expected(true, cluster::LEVEL, 4, vec![72, 0xff, 0xff, 0, 1]),
                expected(false, cluster::COLOR, 10, vec![59, 1, 125, 0, 1, 0]),
            ]);
        }
        *hub.captured_zcl.lock().unwrap() = Some(Vec::new());
        crate::web::test_set_feature(hub.clone(), &startup_lamp.ieee, "color_temp_startup", json!("warmest")).await?;
        crate::web::test_set_feature(hub.clone(), &startup_lamp.ieee, "color_temp_startup", json!("previous")).await?;
        let frames = hub.captured_zcl.lock().unwrap().take().unwrap();
        let startup_frame = |value: u16| {
            let [low, high] = value.to_le_bytes();
            CapturedZcl {
                group:false, address:startup_lamp.nwk, endpoint:Some(11), cluster:cluster::COLOR,
                command:zcl::cmd::WRITE_ATTRIBUTES, manufacturer:None,
                payload:vec![0x10,0x40,types::UINT16,low,high],
            }
        };
        assert_eq!(frames, [startup_frame(400), startup_frame(0xffff)]);
        std::fs::remove_dir_all(directory)?;
        Ok(())
    }

    async fn simulate_tuya_announce(dir: &std::path::Path) {
        let radio = mock_radio().await;
        let mut sensor = device_with(&[tuya::CLUSTER]);
        sensor.model = Some("TS0601".into());
        sensor.manufacturer = Some("_TZE200_yjjdcqsq".into());
        sensor.interviewed = true;
        let mut relay = Device::new("02:00:00:00:00:00:00:02".into(), 0x2345);
        relay.model = Some("TS0601".into());
        relay.manufacturer = Some("_TZE204_dqolcpcp".into());
        relay.interviewed = true;
        relay.endpoints = [2, 1].map(|id| Endpoint {
            id, profile: HA_PROFILE, device_id: 0x0051, in_clusters: vec![tuya::CLUSTER], out_clusters: vec![],
        }).to_vec();
        let mut radar = Device::new("02:00:00:00:00:00:00:03".into(), 0x3456);
        radar.model = Some("TS0601".into());
        radar.manufacturer = Some("_TZE28C1000000_vosmoqsg".into());
        radar.interviewed = true;
        radar.endpoints = vec![relay.endpoints[1].clone()];
        let mut timed = Device::new("02:00:00:00:00:00:00:04".into(), 0x4567);
        timed.model = Some("TS0601".into());
        timed.manufacturer = Some("_TZE204_adlblwab".into());
        timed.interviewed = true;
        timed.endpoints = vec![relay.endpoints[1].clone()];
        let saved = Persisted {
            devices: BTreeMap::from([
                (sensor.ieee.clone(), sensor.clone()),
                (relay.ieee.clone(), relay.clone()),
                (radar.ieee.clone(), radar.clone()),
                (timed.ieee.clone(), timed.clone()),
            ]),
            ..Persisted::default()
        };
        let opts = Options {
            device: "mock".into(), baudrate: 460_800, state_path: dir.join("state.json"),
            channel: 11, tx_power: 0, sniff: false, flow_control: crate::radio::Flow::None,
            logging: mock_logging(),
            ota: Default::default(),
            config_path: dir.join("zhub.toml"),
            startup_overrides: Vec::new(),
            log_override: false,
            default_log_filter: "off".into(),
        };
        let hub = Hub::start(opts, saved, radio).await.unwrap();

        hub.patch_settings(json!({
            "permit_join_seconds": 84,
            "ota": {"max_block_size": 45},
            "mqtt": {"password": "private-fixture"},
        })).unwrap();
        assert_eq!(hub.info().ota.max_block_size, 45);
        assert_eq!(hub.public_settings()["permit_join_seconds"], json!(84));
        assert!(!hub.public_settings().to_string().contains("private-fixture"));
        let path = dir.join("zhub.toml");
        let config = crate::config::FileConfig::load(&path, true).unwrap();
        let mut loaded = store::Settings::default();
        config.apply_preferences(&mut loaded).unwrap();
        assert_eq!(loaded.permit_join_seconds, 84);
        assert_eq!(loaded.mqtt.password.as_deref(), Some("private-fixture"));
        assert_eq!(config.ota.max_block_size, 45);
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(hub.patch_settings(json!({"permit_join_seconds": 12, "ota": {"max_block_size": 65}})).is_err());
        assert_eq!(hub.public_settings()["permit_join_seconds"], json!(84));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

        let announce = |nwk: u16| {
            let mut frame = vec![1];
            frame.extend(nwk.to_le_bytes());
            frame.extend(parse_eui64(&sensor.ieee).unwrap().0);
            frame.push(0); // sleepy end device
            hub.handle_zdo(nwk, 0xfffd, zdo::cluster::DEVICE_ANNCE, &frame);
        };
        let sequence = hub.seq.load(Ordering::Relaxed);
        announce(sensor.nwk);
        assert_eq!(hub.seq.load(Ordering::Relaxed), sequence.wrapping_add(1));
        assert_eq!(hub.tuya_announce_queries.lock().unwrap()[&sensor.ieee].0, sensor.nwk);
        announce(sensor.nwk);
        assert_eq!(hub.seq.load(Ordering::Relaxed), sequence.wrapping_add(1));
        announce(0x5678);
        assert_eq!(hub.seq.load(Ordering::Relaxed), sequence.wrapping_add(2));
        assert_eq!(hub.tuya_announce_queries.lock().unwrap()[&sensor.ieee].0, 0x5678);

        let response = tuya::data_request(1, &[tuya::Datapoint::value(1, 218)]);
        let frame = zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            2, tuya::cmd::DATA_RESPONSE, &response);
        hub.handle_zcl(0x5678, 11, HUB_ENDPOINT, tuya::CLUSTER, &frame, None);
        assert_eq!(hub.device(&sensor.ieee).unwrap().state["temperature"], json!(21.8));

        assert_eq!(tuya_endpoint(&relay), Some(1));
        let payload = tuya::data_request(1, &[
            tuya::Datapoint::bool(1, true), tuya::Datapoint::bool(2, false),
            tuya::Datapoint::bool(3, true), tuya::Datapoint::bool(4, false),
            tuya::Datapoint::bool(0x65, true), tuya::Datapoint::bool(0x66, false),
            tuya::Datapoint::bool(0x68, true), tuya::Datapoint::bool(0x6a, false),
        ]);
        let frame = zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            3, tuya::cmd::DATA_REPORT, &payload);
        hub.handle_zcl(relay.nwk, 2, HUB_ENDPOINT, tuya::CLUSTER, &frame, None);
        assert!(hub.device(&relay.ieee).unwrap().state.is_empty());
        hub.handle_zcl(relay.nwk, 1, HUB_ENDPOINT, tuya::CLUSTER, &frame, None);
        hub.set(&relay.ieee, "state_l8", json!(true)).await.unwrap();
        let command = json!({"state_l12": "ON"});
        crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&relay.ieee), command.as_object().unwrap().clone())
            .await.unwrap();
        let state = hub.device(&relay.ieee).unwrap().state;
        assert_eq!(state["state_l1"], json!(true));
        assert_eq!(state["state_l2"], json!(false));
        assert_eq!(state["state_l3"], json!(true));
        assert_eq!(state["state_l4"], json!(false));
        assert_eq!(state["state_l7"], json!(true));
        assert_eq!(state["state_l8"], json!(true));
        assert_eq!(state["state_l10"], json!(true));
        assert_eq!(state["state_l12"], json!(true));

        *hub.captured_zcl.lock().unwrap() = Some(Vec::new());
        let unknown = hub.set(&relay.ieee, "state_l5", json!("TOGGLE")).await.unwrap_err();
        assert!(unknown.to_string().contains("state is unknown"));
        let toggle = json!({"state_l8":"TOGGLE"});
        for _ in 0..2 {
            crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&relay.ieee), toggle.as_object().unwrap().clone()).await.unwrap();
        }
        let frames = hub.captured_zcl.lock().unwrap().take().unwrap();
        assert_eq!(frames.len(), 2);
        for (frame, value) in frames.iter().zip([0, 1]) {
            assert_eq!((frame.endpoint, frame.cluster, frame.command), (Some(1), tuya::CLUSTER, tuya::cmd::DATA_REQUEST));
            assert_eq!(&frame.payload[2..], &[0x66, tuya::dp_type::BOOL, 0, 1, value]);
        }
        let state = hub.device(&relay.ieee).unwrap().state;
        assert_eq!(state["state_l8"], json!(true));
        assert_eq!(state["state_l7"], json!(true));

        let payload = tuya::data_request(1, &[
            tuya::Datapoint::bool(8, true), tuya::Datapoint::value(16, 0), tuya::Datapoint::enumeration(27, 2),
        ]);
        let frame = zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            4, tuya::cmd::DATA_REPORT, &payload);
        hub.handle_zcl(timed.nwk, 1, HUB_ENDPOINT, tuya::CLUSTER, &frame, None);
        let mut events = hub.subscribe();
        let invalid = json!({"countdown_l8": 50000, "state_l8": "OFF"});
        assert!(crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&timed.ieee), invalid.as_object().unwrap().clone()).await.is_err());
        assert_eq!(hub.device(&timed.ieee).unwrap().state["state_l8"], json!(true));
        let command = json!({"countdown_l8": 90, "state_l8": "OFF"});
        crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&timed.ieee), command.as_object().unwrap().clone())
            .await.unwrap();
        let first = std::iter::from_fn(|| events.try_recv().ok()).find_map(|event| match event {
            Event::Device { device } if device.device.ieee == timed.ieee => Some(device.device.state),
            _ => None,
        }).unwrap();
        assert_eq!(first["state_l8"], json!(false));
        assert_eq!(first["countdown_l8"], json!(0.0));
        let view = hub.devices().into_iter().find(|view| view.device.ieee == timed.ieee).unwrap();
        let mqtt = crate::mqtt::device_payload(&view);
        assert_eq!(mqtt["state_l8"], json!("OFF"));
        assert_eq!(mqtt["countdown_l8"], json!(90.0));
        assert_eq!(mqtt["power_on_behavior"], json!("previous"));
        let exposes = crate::mqtt::exposes(&view);
        let timer = exposes.iter().find(|field| field["property"] == "countdown_l8").unwrap();
        assert_eq!(timer["value_max"], json!(43200.0));
        assert_eq!(timer["endpoint"], json!("l8"));
        assert_eq!(timer["access"], json!(3));

        let payload = tuya::data_request(1, &[tuya::Datapoint::enumeration(1, 1), tuya::Datapoint::bool(104, true)]);
        let frame = zcl::frame(zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            4, tuya::cmd::DATA_REPORT, &payload);
        hub.handle_zcl(radar.nwk, 1, HUB_ENDPOINT, tuya::CLUSTER, &frame, None);
        let command = json!({"state": "OFF", "radar_switch": "ON"});
        crate::mqtt::apply_to(&hub, crate::mqtt::ControlTarget::Device(&radar.ieee), command.as_object().unwrap().clone())
            .await.unwrap();
        let view = hub.devices().into_iter().find(|view| view.device.ieee == radar.ieee).unwrap();
        let mqtt = crate::mqtt::device_payload(&view);
        assert_eq!(mqtt["presence"], json!(true));
        assert_eq!(mqtt["state"], json!("OFF"));
        assert_eq!(mqtt["radar_switch"], json!("ON"));
        let exposes = crate::mqtt::exposes(&view);
        let state = exposes.iter().find(|field| field["property"] == "state").unwrap();
        assert_eq!(state["description"], json!("Function"));
        assert_eq!(state["value_on"], json!("ON"));
        assert_eq!(state["value_off"], json!("OFF"));
    }

    fn assert_tuya_catalog_write(device: &Device, key: &str, requested: Json, expected: tuya::Datapoint) {
        let feature = devices::features(device).into_iter().find(|f| f.key == key).unwrap();
        let value = feature.validate(device, requested).unwrap();
        let Source::Tuya { dp, dp_type, .. } = feature.source else { panic!("{key} is not Tuya") };
        let actual = tuya_datapoint(dp, dp_type, feature.encode(&value).unwrap()).unwrap();
        assert_eq!(tuya::data_request(7, &[actual]), tuya::data_request(7, &[expected]));
    }

    #[test]
    fn tuya_writes_use_the_datapoint_type() {
        assert_eq!(tuya_datapoint(1, tuya::dp_type::BOOL, 1).unwrap(), tuya::Datapoint::bool(1, true));
        assert_eq!(tuya_datapoint(2, tuya::dp_type::ENUM, 0).unwrap(), tuya::Datapoint::enumeration(2, 0));
        assert_eq!(tuya_datapoint(16, tuya::dp_type::VALUE, 215).unwrap(), tuya::Datapoint::value(16, 215));
        assert!(tuya_datapoint(45, tuya::dp_type::BITMAP, 0).is_err());
    }

    #[test]
    fn time_response_supports_both_epochs() {
        // 2026-01-01 00:00:00 UTC, UTC+3
        let now = 1_767_225_600;
        let standard = time_read_response(&[0x0000, 0x0007, 0x0005], now, 10_800, TimeBase::Zigbee2000);
        let since_2000 = (now - SECONDS_1970_TO_2000) as u32;
        let mut expected = vec![0x00, 0x00, 0x00, types::UTC_TIME];
        expected.extend_from_slice(&since_2000.to_le_bytes());
        expected.extend_from_slice(&[0x07, 0x00, 0x00, types::UINT32]);
        expected.extend_from_slice(&(since_2000 + 10_800).to_le_bytes());
        expected.extend_from_slice(&[0x05, 0x00, 0x86]);
        assert_eq!(standard, expected);

        let unix = time_read_response(&[0x0000], now, 0, TimeBase::Unix1970);
        assert_eq!(&unix[4..], &(now as u32).to_le_bytes());
    }

    #[test]
    fn default_names_come_from_definitions_and_stay_unique() {
        let mut sensor = device_with(&[0x0000]);
        sensor.model = Some("SNZB-02P".into());
        let base = devices::default_name(&sensor).unwrap();
        assert_eq!(base, "SNZB-02P");
        assert_eq!(unique_name(base, &sensor.ieee, &["SNZB-02P".into()]), "SNZB-02P 0405");

        let mut thermostat = device_with(&[0x0000, 0xEF00]);
        thermostat.manufacturer = Some("_TZE200_g9a3awaj".into());
        thermostat.model = Some("TS0601".into());
        assert_eq!(devices::default_name(&thermostat).as_deref(), Some("Thermostat"));
    }

    #[test]
    fn model_named_devices_get_their_definition_name_and_stale_keys_go() {
        let mut device = device_with(&[0x0000, 0x0201, 0xFC11]);
        device.model = Some("TRVZB".into());
        device.name = "TRVZB".into();
        device.interviewed = true;
        device.state.insert("on".into(), json!(false));
        device.state.insert("setpoint".into(), json!(19.0));
        let mut data = Persisted::default();
        data.devices.insert(device.ieee.clone(), device.clone());
        apply_default_names(&mut data);
        let device = &data.devices[&device.ieee];
        assert_eq!(device.name, "Radiator valve");
        assert!(!device.state.contains_key("on"));
        assert_eq!(device.state["setpoint"], json!(19.0));

        let mut renamed = device.clone();
        renamed.name = "Living room".into();
        assert!(!untouched_name(&renamed));
        renamed.name = "Termostat".into();
        assert!(untouched_name(&renamed));
        renamed.name = format!("Cihaz {}", &renamed.ieee.replace(':', "")[12..]);
        assert!(untouched_name(&renamed));
    }

    #[test]
    fn settled_write_leaves_newer_pending_value() {
        let mut pending: HashMap<String, BTreeMap<String, Json>> = HashMap::new();
        let ieee = "38:39:8f:ff:fe:de:0d:70";
        pending.entry(ieee.into()).or_default().insert("temperature_calibration".into(), json!(1.0));

        // The user changed the value during the write: the old write must not clear it
        pending.get_mut(ieee).unwrap().insert("temperature_calibration".into(), json!(-0.5));
        settle_pending(&mut pending, ieee, "temperature_calibration", &json!(1.0));
        assert_eq!(pending[ieee]["temperature_calibration"], json!(-0.5));

        settle_pending(&mut pending, ieee, "temperature_calibration", &json!(-0.5));
        assert!(!pending.contains_key(ieee));
    }

    #[test]
    fn a_settings_patch_keeps_what_it_leaves_out() {
        let mut current = json!({"availability_mains_minutes": 10, "mqtt": {"enabled": true, "host": "127.0.0.1", "port": 1883}});
        merge_json(&mut current, json!({"availability_mains_minutes": 1, "mqtt": {"port": 1884}}));
        assert_eq!(current, json!({"availability_mains_minutes": 1, "mqtt": {"enabled": true, "host": "127.0.0.1", "port": 1884}}));
    }
}
