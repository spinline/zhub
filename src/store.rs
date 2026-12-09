//! State kept on disk: network parameters, security counters, stack tables and the
//! device list. A single JSON file, written atomically via a temporary file + rename.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value as Json;

use ziggurat_driver::ziggurat_ieee_802154::types::{Eui64, Key};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NetworkData {
    pub channel: u8,
    pub pan_id: u16,
    pub extended_pan_id: String,
    pub ieee: String,
    pub network_key: String,
    #[serde(default)]
    pub network_key_seq: u8,
    #[serde(default)]
    pub nwk_frame_counter: u32,
    #[serde(default)]
    pub aps_frame_counter: u32,
    #[serde(default)]
    pub update_id: u8,
    pub tx_power: i8,
    #[serde(default)]
    pub counter_reservations: bool,
    #[serde(default)]
    pub concentrator: bool,
    #[serde(default)]
    pub network_manager: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel_mask: Option<u32>,
}

/// A Zigbee group: the members keep the membership themselves (Groups cluster); the hub
/// keeps the name and the member list
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Group {
    pub id: u16,
    pub name: String,
    #[serde(default)]
    pub members: Vec<GroupMember>,
    /// Bridged to Matter as one light (off by default: its lights are there one by one)
    #[serde(default)]
    pub matter: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GroupMember {
    pub ieee: String,
    pub ep: u8,
}

/// Live preferences plus credentials and a compatibility snapshot for backups.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Minutes without a frame before a mains-powered device counts as offline
    pub availability_mains_minutes: u32,
    /// The same for battery devices, which report rarely
    pub availability_battery_minutes: u32,
    /// How long "Permit join" keeps joining open
    pub permit_join_seconds: u8,
    /// Saved log filter, when configured
    #[serde(skip_serializing_if = "Option::is_none")]
    pub log_level: Option<String>,
    pub mqtt: MqttSettings,
    pub matter: MatterSettings,
    /// The web UI's password, as Zigbee2MQTT's `frontend.auth_token`; never sent to the page
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ui_auth: Option<UiAuth>,
}

/// A salted, stretched hash of the web UI password. The derived key is also what the
/// browser keeps in its cookie, so a hash leaked from the state file still logs in; the
/// password itself is not kept anywhere.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UiAuth {
    pub salt: String,
    pub key: String,
}

/// SHA-256 rounds: a guess costs ~10 ms on the router, a login is still instant
const UI_AUTH_ROUNDS: u32 = 20_000;

impl UiAuth {
    pub fn new(password: &str) -> Self {
        let salt = hex(&random_bytes::<16>());
        let key = Self::derive(&salt, password);
        Self { salt, key }
    }

    pub fn derive(salt: &str, password: &str) -> String {
        use sha2::{Digest, Sha256};
        let mut digest = Sha256::new().chain_update(salt.as_bytes()).chain_update(password.as_bytes()).finalize();
        for _ in 1..UI_AUTH_ROUNDS {
            digest = Sha256::new().chain_update(digest).chain_update(password.as_bytes()).finalize();
        }
        hex(&digest)
    }

    pub fn matches(&self, password: &str) -> bool {
        constant_time_eq(Self::derive(&self.salt, password).as_bytes(), self.key.as_bytes())
    }

    /// The cookie the browser shows on every request
    pub fn accepts_key(&self, key: &str) -> bool {
        constant_time_eq(key.as_bytes(), self.key.as_bytes())
    }
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Matter bridge. The setup code (passcode, discriminator) is drawn once and kept, so the
/// printed QR code stays valid.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MatterSettings {
    pub enabled: bool,
    /// 0: not drawn yet
    pub passcode: u32,
    pub discriminator: u16,
}

impl Default for MatterSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            passcode: 0,
            discriminator: 0,
        }
    }
}

/// Matter forbids trivial passcodes (Core spec 5.1.7.1)
const INVALID_PASSCODES: [u32; 12] = [
    0, 11111111, 22222222, 33333333, 44444444, 55555555, 66666666, 77777777, 88888888, 99999999, 12345678,
    87654321,
];

impl MatterSettings {
    /// Draws the setup code if there is none yet
    pub fn ensure_setup_code(&mut self) {
        while self.passcode == 0 || INVALID_PASSCODES.contains(&self.passcode) || self.passcode > 99999998 {
            let bytes = random_bytes::<6>();
            self.passcode = u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) % 99999998 + 1;
            self.discriminator = u16::from_le_bytes([bytes[4], bytes[5]]) & 0x0FFF;
        }
    }
}

/// MQTT bridge, laid out like Zigbee2MQTT's (base topic, Home Assistant discovery)
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MqttSettings {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    /// Stored in the private configuration and backup; the API never returns it
    #[serde(skip_serializing_if = "Option::is_none")]
    pub password: Option<String>,
    pub base_topic: String,
    pub discovery: bool,
    pub discovery_prefix: String,
    /// Log every incoming command (to trace what a client sends)
    pub log_commands: bool,
}

impl Default for MqttSettings {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 1883,
            username: String::new(),
            password: None,
            base_topic: "zigbee2mqtt".into(),
            discovery: true,
            discovery_prefix: "homeassistant".into(),
            log_commands: false,
        }
    }
}

impl MqttSettings {
    fn validate(&self) -> Result<()> {
        let topic_ok = |t: &str| !t.is_empty() && !t.contains(['+', '#']) && !t.starts_with('/') && !t.ends_with('/');
        if self.enabled && self.host.trim().is_empty() {
            bail!("MQTT: enter the broker address");
        }
        if !topic_ok(&self.base_topic) || !topic_ok(&self.discovery_prefix) {
            bail!("MQTT: topics must not be empty, contain + or #, or start/end with /");
        }
        Ok(())
    }
}

/// Zigbee2MQTT's availability defaults: 10 minutes and 25 hours
impl Default for Settings {
    fn default() -> Self {
        Self {
            availability_mains_minutes: 10,
            availability_battery_minutes: 1500,
            permit_join_seconds: 180,
            log_level: None,
            mqtt: MqttSettings::default(),
            matter: MatterSettings::default(),
            ui_auth: None,
        }
    }
}

impl Settings {
    /// For the API: the MQTT password replaced by whether one is set
    pub fn public(&self) -> Json {
        let mut value = serde_json::to_value(self).unwrap_or_default();
        if let Some(matter) = value.get_mut("matter").and_then(Json::as_object_mut) {
            // Shown as the pairing code by the Matter status instead
            matter.remove("passcode");
            matter.remove("discriminator");
        }
        if let Some(mqtt) = value.get_mut("mqtt").and_then(Json::as_object_mut) {
            mqtt.remove("password");
            mqtt.insert("has_password".into(), Json::Bool(self.mqtt.password.is_some()));
        }
        if let Some(object) = value.as_object_mut() {
            object.insert("ui_auth".into(), Json::Bool(self.ui_auth.is_some()));
        }
        value
    }

    pub fn validate(&self) -> anyhow::Result<()> {
        if !(1..=1440).contains(&self.availability_mains_minutes) {
            anyhow::bail!("mains devices: 1-1440 minutes");
        }
        if !(1..=10080).contains(&self.availability_battery_minutes) {
            anyhow::bail!("battery devices: 1-10080 minutes");
        }
        if self.permit_join_seconds == 0 || self.permit_join_seconds == 255 {
            anyhow::bail!("permit join: 1-254 seconds");
        }
        self.mqtt.validate()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkKey {
    pub ieee: String,
    pub key: String,
    #[serde(default)]
    pub rx_counter: u32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Child {
    pub ieee: String,
    pub nwk: u16,
    pub rx_on_when_idle: bool,
    pub router: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_seconds: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Endpoint {
    pub id: u8,
    pub profile: u16,
    pub device_id: u16,
    pub in_clusters: Vec<u16>,
    pub out_clusters: Vec<u16>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Device {
    pub ieee: String,
    pub nwk: u16,
    pub name: String,
    #[serde(default)]
    pub manufacturer: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub router: bool,
    #[serde(default = "default_true")]
    pub rx_on_when_idle: bool,
    #[serde(default)]
    pub endpoints: Vec<Endpoint>,
    #[serde(default)]
    pub interviewed: bool,
    /// Feature key → value (see `devices`)
    #[serde(default)]
    pub state: BTreeMap<String, Json>,
    #[serde(default)]
    pub firmware: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub tuya_firmware_inferred: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ota_file_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub firmware_read_at_ota_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub application_version: Option<u8>,
    #[serde(skip)]
    pub health: DeviceHealth,
    /// Fields older versions kept separately; moved into `state` on load
    #[serde(default, skip_serializing)]
    settings: BTreeMap<String, f64>,
    #[serde(default, skip_serializing)]
    zone_type: Option<u16>,
    #[serde(default, skip_serializing)]
    color_temp_min: Option<u16>,
    #[serde(default, skip_serializing)]
    color_temp_max: Option<u16>,
    #[serde(default)]
    pub last_seen: Option<u64>,
    #[serde(default)]
    pub lqi: Option<u8>,
    /// Received signal strength of the last packet (dBm)
    #[serde(default)]
    pub rssi: Option<i8>,
    /// How the hub drives the device, as Zigbee2MQTT's device options (transition)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub options: BTreeMap<String, Json>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub reporting: BTreeMap<String, crate::hub::reporting::ReportingIntervals>,
    /// Settings read from the device before zhub first configures reporting.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub initial_reporting: BTreeMap<String, crate::hub::reporting::ReportingIntervals>,
    /// Latest reporting settings read from or acknowledged by the device.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub active_reporting: BTreeMap<String, crate::hub::reporting::ReportingIntervals>,
    /// Attributes that explicitly rejected a reading of the reporting configuration.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub unavailable_reporting: BTreeSet<String>,
    /// Interviewed ZCL scale attributes, keyed by endpoint, cluster and attribute.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) metering_factors: BTreeMap<u64, u32>,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Default)]
pub struct DeviceHealth {
    pub first_message: Option<std::time::Instant>,
    pub messages: u64,
    pub leave_count: u64,
    pub network_address_changes: u64,
}

impl Device {
    pub fn new(ieee: String, nwk: u16) -> Self {
        let suffix = ieee.replace(':', "");
        let name = format!("Device {}", &suffix[suffix.len().saturating_sub(4)..]);
        Self {
            ieee,
            nwk,
            name,
            manufacturer: None,
            model: None,
            router: false,
            rx_on_when_idle: true,
            endpoints: Vec::new(),
            interviewed: false,
            state: BTreeMap::new(),
            firmware: None,
            tuya_firmware_inferred: false,
            ota_file_version: None,
            firmware_read_at_ota_version: None,
            application_version: None,
            health: DeviceHealth::default(),
            zone_type: None,
            color_temp_min: None,
            color_temp_max: None,
            settings: BTreeMap::new(),
            last_seen: None,
            lqi: None,
            rssi: None,
            options: BTreeMap::new(),
            reporting: BTreeMap::new(),
            initial_reporting: BTreeMap::new(),
            active_reporting: BTreeMap::new(),
            unavailable_reporting: BTreeSet::new(),
            metering_factors: BTreeMap::new(),
        }
    }

    /// Moves the older version's separate fields into the feature map; the keys are
    /// defined as features under the same names
    fn migrate_legacy(&mut self) {
        for (key, value) in std::mem::take(&mut self.settings) {
            self.state.entry(key).or_insert_with(|| serde_json::json!(value));
        }
        let legacy = [
            ("zone_type", self.zone_type.take()),
            ("color_temp_min", self.color_temp_min.take()),
            ("color_temp_max", self.color_temp_max.take()),
        ];
        for (key, value) in legacy {
            if let Some(value) = value {
                self.state.entry(key.into()).or_insert_with(|| serde_json::json!(value));
            }
        }
    }

    /// The first endpoint hosting a cluster on the server side
    pub fn endpoint_with(&self, cluster: u16) -> Option<u8> {
        self.endpoints
            .iter()
            .find(|ep| ep.in_clusters.contains(&cluster))
            .map(|ep| ep.id)
    }

    /// The endpoint with the cluster as input (server) or output (client)
    pub fn endpoint_with_any(&self, cluster: u16) -> Option<u8> {
        self.endpoint_with(cluster).or_else(|| {
            self.endpoints
                .iter()
                .find(|ep| ep.out_clusters.contains(&cluster))
                .map(|ep| ep.id)
        })
    }

    pub fn has_cluster(&self, cluster: u16) -> bool {
        self.endpoint_with(cluster).is_some()
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Persisted {
    /// Confirmed device-side Scenes table entries, keyed by endpoint/group/id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scenes: Vec<crate::scenes::StoredScene>,
    pub network: Option<NetworkData>,
    /// UART settings selected by the firmware setup screen.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub radio_serial: Option<crate::radio::InstalledFirmwareSerial>,
    #[serde(default)]
    pub settings: Settings,
    #[serde(default)]
    pub link_keys: Vec<LinkKey>,
    #[serde(default)]
    pub children: Vec<Child>,
    #[serde(default)]
    pub devices: BTreeMap<String, Device>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub groups: Vec<Group>,
    /// IDs of deleted groups that devices may still have in their tables.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub retired_group_ids: BTreeSet<u16>,
    /// Matter endpoint per device: ieee → endpoint id. Kept for removed devices too, so an
    /// id is never given to another device (controllers remember them)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub matter_endpoints: BTreeMap<String, u16>,
    /// Values queued for sleepy devices: ieee → (feature → value)
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub pending_writes: BTreeMap<String, BTreeMap<String, Json>>,
}

impl Persisted {
    pub fn next_group_id(&self) -> Option<u16> {
        (1..=0xFFF7).find(|id| {
            !self.retired_group_ids.contains(id) && !self.groups.iter().any(|group| group.id == *id)
        })
    }

    /// A process restart discards all RAM-backed OTA sessions.
    pub fn recover_interrupted_ota(&mut self) -> bool {
        let mut changed = false;
        for device in self.devices.values_mut() {
            let Some(update) = device.state.get_mut("update").and_then(Json::as_object_mut) else {
                continue;
            };
            let (state, reason) = match update.get("state").and_then(Json::as_str) {
                Some("downloading" | "updating" | "cancelling") =>
                    ("interrupted", "Zhub restarted during the firmware update."),
                Some("rebooting") =>
                    ("unverified", "Zhub restarted before the installed firmware could be verified."),
                _ => continue,
            };
            update.insert("state".into(), Json::from(state));
            update.insert("error".into(), Json::from(reason));
            for field in ["progress", "bytes_per_second", "remaining"] {
                update.remove(field);
            }
            changed = true;
        }
        changed
    }

    pub fn load(path: &Path) -> Result<Self> {
        match std::fs::read(path) {
            Ok(bytes) => {
                let mut data: Self = serde_json::from_slice(&bytes)
                    .with_context(|| format!("cannot parse {}", path.display()))?;
                for device in data.devices.values_mut() {
                    device.migrate_legacy();
                }
                Ok(data)
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e).with_context(|| format!("cannot open {}", path.display())),
        }
    }

    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(dir)?;
        let tmp = path.with_extension("json.tmp");
        let bytes = serde_json::to_vec_pretty(self)?;
        {
            // Holds the network key: owner-readable only
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&bytes)?;
            file.sync_all()?;
        }
        std::fs::rename(&tmp, path)?;
        std::fs::File::open(dir)?.sync_all()?;
        Ok(())
    }
}

/// EUI64s travel little-endian over the air; people read them most significant byte first
pub fn eui64_to_string(eui64: &Eui64) -> String {
    eui64
        .0
        .iter()
        .rev()
        .map(|b| format!("{b:02x}"))
        .collect::<Vec<_>>()
        .join(":")
}

pub fn parse_eui64(text: &str) -> Result<Eui64> {
    let mut bytes: [u8; 8] = decode_hex(&text.replace(':', ""))?;
    bytes.reverse();
    Ok(Eui64(bytes))
}

pub fn key_to_string(key: &Key) -> String {
    key.0.iter().map(|b| format!("{b:02x}")).collect()
}

pub fn parse_key(text: &str) -> Result<Key> {
    Ok(Key(decode_hex(text)?))
}

fn decode_hex<const N: usize>(text: &str) -> Result<[u8; N]> {
    if text.len() != N * 2 {
        bail!("expected a {N}-byte hex value: {text}");
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[i * 2..i * 2 + 2], 16)
            .with_context(|| format!("invalid hex value: {text}"))?;
    }
    Ok(out)
}

pub fn random_bytes<const N: usize>() -> [u8; N] {
    let mut out = [0u8; N];
    getrandom::fill(&mut out).expect("the operating system failed to produce random bytes");
    out
}

pub fn new_network(ieee: &Eui64, channel: u8, tx_power: i8) -> NetworkData {
    // Besides 0x0000 and 0xFFFF, everything from 0xFFF0 up is reserved
    let pan_id = loop {
        let candidate = u16::from_le_bytes(random_bytes());
        if (0x0001..0xFFF0).contains(&candidate) {
            break candidate;
        }
    };
    NetworkData {
        channel,
        pan_id,
        extended_pan_id: eui64_to_string(&Eui64(random_bytes())),
        ieee: eui64_to_string(ieee),
        network_key: key_to_string(&Key(random_bytes())),
        network_key_seq: 0,
        nwk_frame_counter: 0,
        aps_frame_counter: 0,
        update_id: 0,
        tx_power,
        counter_reservations: true,
        concentrator: false,
        network_manager: 0,
        channel_mask: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retired_group_ids_are_not_reused_after_reload() {
        let mut old: Persisted = serde_json::from_value(serde_json::json!({"network": null})).unwrap();
        assert_eq!(old.next_group_id(), Some(1));
        old.retired_group_ids.insert(1);
        old.groups.push(Group { id: 2, name: "Lamps".into(), members: Vec::new(), matter: false });
        let reloaded: Persisted = serde_json::from_slice(&serde_json::to_vec(&old).unwrap()).unwrap();
        assert_eq!(reloaded.next_group_id(), Some(3));
    }

    #[test]
    fn eui64_round_trips_in_display_order() {
        // The dongle's address as read over the air: 1c 48 99 fe ff b1 5c 6c
        let eui64 = Eui64([0x1c, 0x48, 0x99, 0xfe, 0xff, 0xb1, 0x5c, 0x6c]);
        let text = eui64_to_string(&eui64);
        assert_eq!(text, "6c:5c:b1:ff:fe:99:48:1c");
        assert_eq!(parse_eui64(&text).unwrap(), eui64);
    }

    #[test]
    fn key_round_trips() {
        let key = Key(*b"ZigBeeAlliance09");
        assert_eq!(parse_key(&key_to_string(&key)).unwrap(), key);
    }

    /// A file written by the previous version must migrate without loss
    #[test]
    fn migrates_previous_state_format() {
        let old = serde_json::json!({
            "network": null,
            "devices": {
                "38:39:8f:ff:fe:de:0d:70": {
                    "ieee": "38:39:8f:ff:fe:de:0d:70", "nwk": 27483, "name": "SNZB-02P",
                    "model": "SNZB-02P", "zone_type": null, "color_temp_min": 153,
                    "state": {"battery": 100, "temperature": 21.3},
                    "settings": {"temperature_calibration": 1.0}
                }
            }
        });
        let dir = std::env::temp_dir().join(format!("zhub-migrate-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("state.json");
        std::fs::write(&path, serde_json::to_vec(&old).unwrap()).unwrap();

        let data = Persisted::load(&path).unwrap();
        let device = &data.devices["38:39:8f:ff:fe:de:0d:70"];
        assert_eq!(device.state["temperature"], serde_json::json!(21.3));
        assert_eq!(device.state["temperature_calibration"], serde_json::json!(1.0));
        assert_eq!(device.state["color_temp_min"], serde_json::json!(153));
        let saved = serde_json::to_value(device).unwrap();
        assert!(saved.get("settings").is_none() && saved.get("zone_type").is_none());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn ota_restart_recovers_only_interrupted_sessions() {
        let mut data = Persisted::default();
        for state in ["downloading", "updating", "cancelling", "rebooting", "idle", "available", "failed"] {
            let mut device = Device::new(state.to_owned(), 1);
            device.state.insert("update".into(), serde_json::json!({
                "state": state, "installed_version": 12, "latest_version": 15,
                "progress": 75, "bytes_per_second": 60, "remaining": 5
            }));
            data.devices.insert(state.to_owned(), device);
        }
        let mut waiting = Device::new("waiting".to_owned(), 1);
        waiting.state.insert("update".into(), serde_json::json!({
            "state": "waiting_for_device", "operation": "start"
        }));
        data.devices.insert(waiting.ieee.clone(), waiting);
        let bytes = serde_json::to_vec(&data).unwrap();
        let mut restored: Persisted = serde_json::from_slice(&bytes).unwrap();
        assert!(restored.recover_interrupted_ota());
        for (old, new) in [("downloading", "interrupted"), ("updating", "interrupted"), ("cancelling", "interrupted"), ("rebooting", "unverified")] {
            let update = &restored.devices[old].state["update"];
            assert_eq!(update["state"], new);
            assert_eq!(update["installed_version"], 12);
            assert_eq!(update["latest_version"], 15);
            assert!(update.get("progress").is_none());
            assert!(update["error"].is_string());
        }
        for status in ["idle", "available", "failed", "waiting"] {
            assert_eq!(data.devices[status].state, restored.devices[status].state);
        }
        assert!(!restored.recover_interrupted_ota());
    }

    #[test]
    fn rejects_short_hex() {
        assert!(parse_eui64("00:11").is_err());
    }
}

#[cfg(test)]
mod ui_auth_tests {
    use super::*;

    #[test]
    fn the_password_is_kept_as_a_salted_hash() {
        let auth = UiAuth::new("hunter22");
        assert!(auth.matches("hunter22"));
        assert!(!auth.matches("hunter23"));
        assert!(auth.accepts_key(&auth.key));
        assert!(!auth.accepts_key("x"));
        // Another salt, another key for the same password
        assert_ne!(UiAuth::new("hunter22").key, auth.key);
        // The page learns only whether a password is set
        let settings = Settings { ui_auth: Some(auth.clone()), ..Settings::default() };
        let public = settings.public().to_string();
        assert!(public.contains("\"ui_auth\":true"));
        assert!(!public.contains(&auth.key) && !public.contains(&auth.salt));
    }
}
