//! MQTT bridge, laid out like Zigbee2MQTT so tools made for it work:
//! - `<base>/<name>`: device or group state (retained), lights also as `state`/`brightness`
//! - `<base>/<name>/set`: commands, with Zigbee2MQTT's `state: ON/OFF/TOGGLE` and
//!   `brightness` besides the feature keys
//! - `<base>/<name>/action`: button presses (not retained)
//! - `<base>/<name>/availability`: `{"state":"online"}` or `offline` (retained)
//! - `<base>/bridge/state`, `<base>/bridge/info`, `<base>/bridge/devices` (with
//!   Zigbee2MQTT's `exposes`), `<base>/bridge/groups`
//! - `<base>/bridge/health`: periodic health snapshot (retained)
//! - `<base>/bridge/request/permit_join` and `restart`
//! - Home Assistant discovery under `<prefix>/…/config`
//!
//! The connection restarts when the settings change.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::Duration;

use rumqttc::{AsyncClient, Event as MqttEvent, Incoming, LastWill, MqttOptions, QoS};
use anyhow::Context as _;
use serde::Serialize;
use serde_json::{Map, Value as Json, json};
use tokio::sync::{broadcast, mpsc};
use tracing::{debug, info, warn};

use crate::devices::{Access, Card, Feature, Kind, Place, Source};
use crate::hub::{DeviceView, Event, Hub};
use crate::store::{Device, Group, MqttSettings};
use crate::z2m_light;

/// Keys a light or climate entity already covers
const LIGHT_KEYS: &[&str] = &["on", "level", "color_temp"];
const CLIMATE_KEYS: &[&str] = &["temperature", "setpoint", "system_mode", "heating"];
const IKEA_LEVEL_CONFIG_KEYS: &[&str] = &["current_level_startup", "on_level", "execute_if_off"];
/// Binary features Zigbee2MQTT publishes as words (on, off) rather than true/false
const BINARY_WORDS: &[(&str, &str, &str)] = &[("child_lock", "LOCK", "UNLOCK"), ("open_window", "ON", "OFF")];

fn relay_channel(key: &str) -> Option<&str> {
    relay_endpoint(key.strip_prefix("state_")?)
}

fn relay_endpoint(channel: &str) -> Option<&str> {
    matches!(channel, "l1" | "l2" | "l3" | "l4" | "l5" | "l6" | "l7" | "l8" | "l9" | "l10" | "l11" | "l12")
        .then_some(channel)
}

fn relay_option(key: &str) -> Option<(&'static str, &str)> {
    ["countdown", "power_on_behavior"].into_iter().find_map(|name| {
        let channel = key.strip_prefix(name)?.strip_prefix('_')?;
        Some((name, relay_endpoint(channel)?))
    })
}

fn tuya_switch(feature: &Feature) -> bool {
    matches!(feature.source, Source::Tuya { .. })
        && matches!(feature.kind, Kind::Binary)
        && (matches!(feature.key.as_str(), "state" | "on") || relay_channel(feature.key.as_str()).is_some())
}

fn tuya_state_feature(features: &[Feature]) -> Option<&Feature> {
    features.iter().filter(|f| tuya_switch(f)).find(|f| f.key == "state")
        .or_else(|| features.iter().filter(|f| tuya_switch(f)).find(|f| f.key == "on"))
}

fn tuya_writable_relay(feature: &Feature) -> bool {
    feature.access == Access::ReadWrite && tuya_switch(feature)
        && matches!(feature.source, Source::Tuya { dp_type: crate::tuya::dp_type::BOOL, .. })
}

pub(crate) fn tuya_single_relay(device: &Device, feature: &Feature) -> bool {
    feature.key == "on" && crate::devices::card(device) == Card::Outlet && tuya_writable_relay(feature)
}

pub(crate) fn tuya_relay_toggle(device: &Device, feature: &Feature) -> bool {
    tuya_single_relay(device, feature)
        || relay_channel(feature.key.as_str()).is_some() && tuya_writable_relay(feature)
}

fn binary_words(key: &str, device: Option<&Device>) -> Option<(&'static str, &'static str)> {
    if relay_channel(key).is_some() || device.is_some_and(|device|
        crate::devices::catalog::mqtt_on_off(device, key)
            || key == "state" && tuya_state_feature(&crate::devices::feature_snapshot(device)).is_some()) {
        Some(("ON", "OFF"))
    } else {
        BINARY_WORDS.iter().find(|(k, _, _)| *k == key).map(|&(_, on, off)| (on, off))
    }
}

const HA_MODES: &[&str] = &["off", "heat", "auto", "cool", "heat_cool", "dry", "fan_only"];

const HEALTH_INTERVAL: Duration = Duration::from_secs(10 * 60);

#[derive(Clone, Copy, Default, Serialize)]
struct MqttHealth {
    connected: bool,
    queued: usize,
    published: u64,
    received: u64,
}

pub async fn run(hub: Arc<Hub>) {
    let health = Arc::new(Mutex::new(MqttHealth::default()));
    let mut settings = hub.mqtt_settings();
    loop {
        let current = settings.borrow_and_update().clone();
        if current.enabled {
            hub.set_mqtt_status("connecting");
            tokio::select! {
                () = session(hub.clone(), current, health.clone()) => {}
                _ = settings.changed() => info!("MQTT settings changed, reconnecting"),
            }
        } else {
            hub.set_mqtt_status("disabled");
            if settings.changed().await.is_err() {
                return;
            }
        }
    }
}

/// MQTT topic levels cannot hold wildcards
pub fn topic_name(name: &str) -> String {
    name.replace(['+', '#', '/'], "_")
}

struct Bridge {
    hub: Arc<Hub>,
    client: AsyncClient,
    cfg: MqttSettings,
    /// Retained topics published per device or group ("group:<id>"), to clear them later
    state_topics: HashMap<String, String>,
    discovery: HashMap<String, BTreeMap<String, String>>,
    /// A device or group got a new topic: bridge/info lists the names too
    renamed: bool,
    scene_payload: Option<String>,
    health: Arc<Mutex<MqttHealth>>,
}

async fn session(hub: Arc<Hub>, cfg: MqttSettings, health: Arc<Mutex<MqttHealth>>) {
    {
        let mut stats = health.lock().unwrap();
        stats.connected = false;
        stats.queued = 0;
    }
    let id = hub.hub_ieee().replace(':', "");
    let mut options = MqttOptions::new(format!("zhub-{id}"), cfg.host.trim(), cfg.port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_max_packet_size(256 * 1024, 256 * 1024);
    if !cfg.username.is_empty() {
        options.set_credentials(cfg.username.clone(), cfg.password.clone().unwrap_or_default());
    }
    let state_topic = format!("{}/bridge/state", cfg.base_topic);
    options.set_last_will(LastWill::new(&state_topic, r#"{"state":"offline"}"#, QoS::AtLeastOnce, true));
    let (client, mut eventloop) = AsyncClient::new(options, 512);

    // The event loop runs on its own so publishing never waits on it
    let (incoming_tx, mut incoming) = mpsc::unbounded_channel();
    let poller_hub = hub.clone();
    let poller_health = health.clone();
    let _poller = AbortOnDrop(tokio::spawn(async move {
        loop {
            let event = eventloop.poll().await;
            {
                let mut stats = poller_health.lock().unwrap();
                stats.queued = eventloop.pending.len();
                match &event {
                    Ok(MqttEvent::Incoming(Incoming::ConnAck(_))) => stats.connected = true,
                    Ok(MqttEvent::Incoming(Incoming::Publish(_))) => stats.received += 1,
                    Ok(MqttEvent::Incoming(Incoming::PubAck(_))) => stats.published += 1,
                    Err(_) => stats.connected = false,
                    _ => {}
                }
            }
            match event {
                Ok(MqttEvent::Incoming(Incoming::ConnAck(_))) => {
                    poller_hub.set_mqtt_status("connected");
                    let _ = incoming_tx.send(None);
                }
                Ok(MqttEvent::Incoming(Incoming::Publish(p))) => {
                    let _ = incoming_tx.send(Some(p));
                }
                Ok(_) => {}
                Err(e) => {
                    poller_hub.set_mqtt_status(format!("error: {e}"));
                    warn!("MQTT: {e}; retrying in 10 s");
                    tokio::time::sleep(Duration::from_secs(10)).await;
                }
            }
        }
    }));

    let mut bridge = Bridge {
        hub: hub.clone(),
        client,
        cfg,
        state_topics: HashMap::new(),
        discovery: HashMap::new(),
        renamed: false,
        scene_payload: None,
        health,
    };
    let mut events = hub.subscribe();
    let mut health_timer = tokio::time::interval(HEALTH_INTERVAL);
    health_timer.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    health_timer.reset();
    loop {
        tokio::select! {
            message = incoming.recv() => match message {
                // (Re)connected: announce, subscribe and publish everything
                Some(None) => {
                    info!("MQTT connected to {}:{}", bridge.cfg.host, bridge.cfg.port);
                    bridge.state_topics.clear();
                    bridge.discovery.clear();
                    bridge.scene_payload = None;
                    bridge.connected().await;
                    bridge.publish_health().await;
                    health_timer.reset();
                }
                Some(Some(publish)) => bridge.incoming(&publish.topic, &publish.payload, publish.retain).await,
                None => break,
            },
            _ = health_timer.tick() => bridge.publish_health().await,
            event = events.recv() => match event {
                Ok(event) => {
                    bridge.hub_event(event).await;
                    if std::mem::take(&mut bridge.renamed) {
                        bridge.publish_info().await;
                    }
                }
                // Missed events: publish the whole picture again
                Err(broadcast::error::RecvError::Lagged(_)) => bridge.publish_all().await,
                Err(broadcast::error::RecvError::Closed) => break,
            },
        }
    }
}

/// The connection's event loop ends with the session (e.g. when the settings change)
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

impl Bridge {
    fn base(&self) -> &str {
        &self.cfg.base_topic
    }

    async fn publish(&self, topic: &str, payload: String, retain: bool) {
        if let Err(e) = self.client.publish(topic, QoS::AtLeastOnce, retain, payload).await {
            debug!("MQTT publish to {topic} failed: {e}");
        }
    }

    async fn connected(&mut self) {
        let base = self.base().to_owned();
        for topic in [
            format!("{base}/+/set"),
            format!("{base}/+/set/+"),
            format!("{base}/+/get"),
            format!("{base}/+/get/+"),
            format!("{base}/bridge/request/+"),
            format!("{base}/bridge/request/device/reporting/+"),
            format!("{base}/bridge/request/device/ota_update/#"),
            format!("{base}/bridge/request/device/configure_reporting"),
            format!("{base}/bridge/request/device/options"),
            format!("{}/status", self.cfg.discovery_prefix),
        ] {
            if let Err(e) = self.client.subscribe(topic, QoS::AtLeastOnce).await {
                warn!("MQTT subscribe failed: {e}");
            }
        }
        self.publish(&format!("{base}/bridge/state"), r#"{"state":"online"}"#.into(), true).await;
        self.publish_all().await;
    }

    async fn publish_health(&self) {
        let mqtt = *self.health.lock().unwrap();
        if !mqtt.connected {
            return;
        }
        let (os, process) = system_health(self.hub.uptime_seconds());
        let payload = json!({
            "response_time": crate::networkmap::now_ms(),
            "os": os,
            "process": process,
            "mqtt": mqtt,
            "devices": self.hub.mqtt_device_health(),
            "zhub": self.hub.network_health(),
        });
        self.publish(&format!("{}/bridge/health", self.base()), payload.to_string(), true).await;
    }

    async fn publish_all(&mut self) {
        self.publish_info().await;
        let devices = self.hub.devices();
        self.publish_bridge_lists(&devices).await;
        for view in &devices {
            self.device_state(view).await;
        }
        let groups = self.hub.groups();
        for group in &groups {
            self.group_state(group, &devices).await;
        }
    }

    async fn publish_bridge_lists(&mut self, devices: &[DeviceView]) {
        let payload=serde_json::to_string(&self.hub.automation_scenes()).unwrap();
        if self.scene_payload.as_ref()!=Some(&payload) {
            self.publish(&format!("{}/bridge/scenes",self.base()),payload.clone(),true).await;
            self.scene_payload=Some(payload);
        }
        let list: Vec<Json> = devices
            .iter()
            .map(|v| {
                json!({
                    "ieee_address": v.device.ieee,
                    "network_address": v.device.nwk,
                    "friendly_name": topic_name(&v.device.name),
                    "type": if v.device.router { "Router" } else { "EndDevice" },
                    "power_source": if v.device.rx_on_when_idle { "Mains (single phase)" } else { "Battery" },
                    "model_id": v.device.model,
                    "manufacturer": v.device.manufacturer,
                    "supported": v.definition.is_some(),
                    "disabled": false,
                    "interviewing": v.interviewing,
                    "interview_completed": v.device.interviewed,
                    "endpoints": v.device.endpoints.iter().map(|ep| (ep.id.to_string(),json!({
                        "clusters":{"input":ep.in_clusters,"output":ep.out_clusters},
                        "scenes":self.hub.scene_list(&v.device.ieee,Some(ep.id),None).unwrap_or_default().iter().map(|s|json!({"id":s["id"],"name":s["name"]})).collect::<Vec<_>>()
                    }))).collect::<Map<String,Json>>(),
                    "definition": v.definition.as_ref().map(|d| json!({
                        "model": d.display_model.as_ref().map(|name|name.as_str()).or(v.device.model.as_deref()),
                        "vendor": d.vendor,
                        "description": d.description,
                        "exposes": exposes(v),
                        "options": options(v),
                        "supports_ota": v.ota_supported,
                        "source": "native",
                    })),
                })
            })
            .collect();
        self.publish(&format!("{}/bridge/devices", self.base()), Json::Array(list).to_string(), true)
            .await;
        let groups: Vec<Json> = self
            .hub
            .groups()
            .iter()
            .map(|g| {
                json!({
                    "id": g.id,
                    "friendly_name": topic_name(&g.name),
                    "scenes": self.hub.scene_list(&format!("group:{}",g.id),None,None).unwrap_or_default(),
                    "members": g.members.iter().map(|m| json!({"ieee_address": m.ieee, "endpoint": m.ep})).collect::<Vec<_>>(),
                })
            })
            .collect();
        self.publish(&format!("{}/bridge/groups", self.base()), Json::Array(groups).to_string(), true)
            .await;
    }

    /// Zigbee2MQTT's bridge info: tools find the bridge by it
    async fn publish_info(&self) {
        let info = self.hub.info();
        let remaining = self.hub.permit_remaining();
        let now_ms = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64);
        let devices: Map<String, Json> = self.hub.devices().iter().map(|v| (v.device.ieee.clone(), json!({"friendly_name": v.device.name}))).collect();
        let groups: Map<String, Json> = self.hub.groups().iter().map(|g| (g.id.to_string(), json!({"friendly_name": g.name}))).collect();
        let payload = json!({
            "version": format!("zhub {}", info.version),
            "commit": null,
            "coordinator": {"ieee_address": format!("0x{}", info.ieee.replace(':', "")), "type": "Spinel", "meta": {"firmware": info.radio_firmware}},
            "network": {"channel": info.channel, "pan_id": info.pan_id, "extended_pan_id": info.extended_pan_id},
            "log_level": info.log_level,
            "permit_join": remaining > 0,
            "permit_join_end": if remaining > 0 { json!(now_ms + remaining * 1000) } else { Json::Null },
            "restart_required": false,
            "config": {"devices": devices, "groups": groups},
        });
        self.publish(&format!("{}/bridge/info", self.base()), payload.to_string(), true).await;
    }

    /// `bridge/request/<name>` as Zigbee2MQTT takes it
    fn request(&self, name: &str, payload: &[u8]) {
        let body: Json = serde_json::from_slice(payload).unwrap_or(Json::Null);
        match name {
            "permit_join" => {
                // {"value": bool, "time": s}, {"time": s} or a bare bool
                let on = body.get("value").and_then(Json::as_bool).or(body.as_bool());
                let time = body.get("time").and_then(Json::as_u64);
                let seconds = match (on, time) {
                    (Some(false), _) | (None, Some(0)) => 0,
                    (_, Some(t)) => t.min(254) as u8,
                    _ => self.hub.public_settings()["permit_join_seconds"].as_u64().unwrap_or(180).min(254) as u8,
                };
                if let Err(e) = self.hub.permit_join(seconds) {
                    warn!("MQTT permit_join: {e:#}");
                }
            }
            "restart" => self.hub.request_restart("MQTT"),
            "networkmap" => {
                // "raw", or {"type": "raw", "routes": true, "transaction": …}
                let text = String::from_utf8_lossy(payload).trim().trim_matches('"').to_owned();
                let kind = body.get("type").and_then(Json::as_str).map_or(text, str::to_owned);
                let routes = body.get("routes").and_then(Json::as_bool).unwrap_or(false);
                let transaction = body.get("transaction").cloned();
                let (hub, client, topic) = (self.hub.clone(), self.client.clone(), format!("{}/bridge/response/networkmap", self.base()));
                // A scan takes seconds: off the bridge's loop
                tokio::spawn(async move {
                    let result = if z2m_networkmap_format(&kind) {
                        let map = hub.network_map(routes).await;
                        crate::networkmap::render(&map, &kind, routes, crate::networkmap::now_ms())
                    } else {
                        Err(anyhow::anyhow!("Type '{kind}' not supported, allowed are: {}", crate::networkmap::FORMATS.join(",")))
                    };
                    let mut response = match result {
                        Ok(data) => json!({ "data": data, "status": "ok" }),
                        Err(e) => json!({ "data": {}, "status": "error", "error": format!("{e:#}") }),
                    };
                    if let Some(t) = transaction {
                        response["transaction"] = t;
                    }
                    if let Err(e) = client.publish(topic, QoS::AtLeastOnce, false, response.to_string()).await {
                        warn!("MQTT networkmap response not sent: {e}");
                    }
                });
            }
            request if request.starts_with("device/ota_update/") => {
                let operation=request["device/ota_update/".len()..].to_owned();
                let topic=format!("{}/bridge/response/{request}",self.base());
                let (hub,client)=(self.hub.clone(),self.client.clone());
                tokio::spawn(async move {
                    let id=body.get("id").and_then(Json::as_str);
                    let result=async {
                        let id=id.context("device OTA request needs an id")?;
                        let ieee=hub.ota_mqtt_id(id)?;
                        match operation.as_str() {
                            "check"=>{
                                let mut data=hub.ota_check(&ieee).await?;
                                data["id"]=json!(id);
                                Ok(data)
                            }
                            "update/abort"=>{hub.ota_cancel(&ieee).await?;Ok(json!({"id":id}))}
                            "update"=>{
                                let start=hub.ota_start(&ieee).await?;
                                if start["state"] == "waiting_for_device" {
                                    return Ok(json!({"id":id,"state":"waiting_for_device"}));
                                }
                                loop {
                                    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
                                    let status=hub.ota_status(&ieee)?;
                                    match status["state"].as_str() {
                                        Some("waiting_for_device")=>break Ok(json!({"id":id,"state":"waiting_for_device"})),
                                        Some("downloading"|"updating"|"rebooting"|"cancelling")=>{}
                                        Some("idle") if status["latest_version"].is_number()=>break Ok(json!({
                                            "id":id,"from":{"file_version":start["installed_version"]},
                                            "to":{"file_version":status["latest_version"]}})),
                                        _=>anyhow::bail!("{}",status["error"].as_str().unwrap_or("OTA update did not complete")),
                                    }
                                }
                            }
                            _=>anyhow::bail!("unsupported OTA operation"),
                        }
                    }.await;
                    let mut response=match result {
                        Ok(data)=>json!({"status":"ok","data":data}),
                        Err(error)=>json!({"status":"error","data":{"id":id},"error":format!("{error:#}")}),
                    };
                    if let Some(transaction)=body.get("transaction") {response["transaction"]=transaction.clone();}
                    if let Err(error)=client.publish(topic,QoS::AtLeastOnce,false,response.to_string()).await {
                        warn!("MQTT OTA response not sent: {error}");
                    }
                });
            }
            "device/reporting/read" | "device/reporting/configure" | "device/configure_reporting" | "device/options" => {
                let operation = match name {
                    "device/reporting/read" => "read",
                    "device/options" => "options",
                    _ => "configure",
                };
                let name = if name == "device/configure_reporting" { "device/reporting/configure" } else { name };
                let topic = format!("{}/bridge/response/{name}", self.base());
                let (hub, client) = (self.hub.clone(), self.client.clone());
                tokio::spawn(async move {
                    let transaction = body.get("transaction").cloned();
                    let mut response = match hub.mqtt_reporting(operation, body).await {
                        Ok(data) => json!({"data": data, "status": "ok"}),
                        Err(e) => json!({"data": {}, "status": "error", "error": format!("{e:#}")}),
                    };
                    if let Some(transaction) = transaction {
                        response["transaction"] = transaction;
                    }
                    if let Err(e) = client.publish(topic, QoS::AtLeastOnce, false, response.to_string()).await {
                        warn!("MQTT reporting response not sent: {e}");
                    }
                });
            }
            _ => debug!("MQTT bridge request {name} not supported"),
        }
    }

    async fn hub_event(&mut self, event: Event) {
        match event {
            Event::Device { device } => {
                self.device_state(&device).await;
                // A member's change moves its groups' state
                let devices = self.hub.devices();
                for group in self.hub.groups().iter().filter(|g| g.members.iter().any(|m| m.ieee == device.device.ieee)) {
                    self.group_state(group, &devices).await;
                }
                self.publish_bridge_lists(&devices).await;
            }
            Event::Scenes => {
                self.publish_bridge_lists(&self.hub.devices()).await;
            }
            Event::Removed { ieee } => {
                self.clear(&ieee).await;
                self.publish_bridge_lists(&self.hub.devices()).await;
            }
            Event::Groups { groups } => {
                let devices = self.hub.devices();
                let keys: Vec<String> = self.state_topics.keys().filter(|k| k.starts_with("group:")).cloned().collect();
                for key in keys {
                    if !groups.iter().any(|g| key == format!("group:{}", g.id)) {
                        self.clear(&key).await;
                    }
                }
                for group in &groups {
                    self.group_state(group, &devices).await;
                }
                self.publish_bridge_lists(&devices).await;
            }
            Event::Action { ieee, name, action, action_group, action_rate, .. } => {
                self.publish(&format!("{}/{}/action", self.base(), topic_name(&name)), action.clone(), false).await;
                // Zigbee2MQTT also puts the action into a state message; not retained, so the
                // press is not replayed
                if let Some(view) = self.hub.device_view(&ieee)
                    && let Some(topic) = self.state_topics.get(&ieee)
                {
                    let mut payload = device_payload(&view);
                    payload["action"] = json!(action);
                    if let Some(rate) = action_rate { payload["action_rate"] = json!(rate); }
                    if let Some(group) = action_group { payload["action_group"] = json!(group); }
                    self.publish(topic, payload.to_string(), false).await;
                }
            }
            Event::PermitJoin { .. } | Event::Settings => self.publish_info().await,
        }
    }

    /// Forgets a device's or group's retained topics
    async fn clear(&mut self, key: &str) {
        if let Some(topic) = self.state_topics.remove(key) {
            self.publish(&topic, String::new(), true).await;
            self.publish(&format!("{topic}/availability"), String::new(), true).await;
        }
        for topic in self.discovery.remove(key).unwrap_or_default().into_keys() {
            self.publish(&topic, String::new(), true).await;
        }
    }

    /// Retained state topic, moved when the name changes
    async fn state_topic(&mut self, key: &str, name: &str) -> String {
        let topic = format!("{}/{}", self.base(), topic_name(name));
        if let Some(old) = self.state_topics.insert(key.to_owned(), topic.clone())
            && old != topic
        {
            // As Zigbee2MQTT's rename: the old retained state and availability go
            self.publish(&old, String::new(), true).await;
            self.publish(&format!("{old}/availability"), String::new(), true).await;
            self.renamed = true;
        }
        topic
    }

    async fn device_state(&mut self, view: &DeviceView) {
        let topic = self.state_topic(&view.device.ieee, &view.device.name).await;
        self.publish(&topic, device_payload(view).to_string(), true).await;
        let availability = json!({"state": if view.offline { "offline" } else { "online" }});
        self.publish(&format!("{topic}/availability"), availability.to_string(), true).await;
        if self.cfg.discovery {
            let ieee = &view.device.ieee;
            if view.card == Card::Outlet && !self.discovery.contains_key(ieee) {
                // Older zhub versions advertised outlets as lights. The retained
                // light config can outlive the bridge's in-memory discovery cache.
                let old_light = device_config_topic(&self.cfg, "light", &ieee.replace(':', ""), "light");
                self.publish(&old_light, String::new(), true).await;
            }
            let configs = device_discovery(view, &self.cfg, &topic);
            self.update_discovery(ieee.clone(), configs).await;
        }
    }

    async fn group_state(&mut self, group: &Group, devices: &[DeviceView]) {
        let key = format!("group:{}", group.id);
        let topic = self.state_topic(&key, &group.name).await;
        let (payload, light) = group_payload(group, devices);
        self.publish(&topic, payload.to_string(), true).await;
        if self.cfg.discovery {
            let mut configs = BTreeMap::new();
            if let Some(light) = light {
                let mut config = light;
                config.insert("name".into(), Json::Null);
                config.insert("command_topic".into(), json!(format!("{topic}/set")));
                config.insert("unique_id".into(), json!(format!("zhub_group_{}_light", group.id)));
                config.insert(
                    "device".into(),
                    json!({"identifiers": [format!("zhub_group_{}", group.id)], "name": group.name, "model": "Group", "manufacturer": "zhub"}),
                );
                self.common(&mut config, &topic);
                configs.insert(group_config_topic(&self.cfg, group.id), Json::Object(config));
            }
            self.update_discovery(key, configs).await;
        }
    }

    fn common(&self, config: &mut Map<String, Json>, state_topic: &str) {
        common_fields(config, &self.cfg, state_topic);
    }

    /// Publishes changed configs and removes the ones that went away
    async fn update_discovery(&mut self, key: String, configs: BTreeMap<String, Json>) {
        let new: BTreeMap<String, String> = configs.into_iter().map(|(t, c)| (t, c.to_string())).collect();
        let old = self.discovery.remove(&key).unwrap_or_default();
        for (topic, payload) in &new {
            if old.get(topic) != Some(payload) {
                self.publish(topic, payload.clone(), true).await;
            }
        }
        for topic in old.keys().filter(|t| !new.contains_key(*t)) {
            self.publish(topic, String::new(), true).await;
        }
        self.discovery.insert(key, new);
    }

    async fn incoming(&mut self, topic: &str, payload: &[u8], retained: bool) {
        if topic == format!("{}/status", self.cfg.discovery_prefix) {
            // Home Assistant restarted: announce everything again
            if payload == b"online" {
                self.discovery.clear();
                self.publish_all().await;
            }
            return;
        }
        // The broker replays stored messages when we (re)subscribe. State topics
        // may be retained, but stale control requests must not run again.
        if retained {
            debug!("Ignoring retained MQTT request on {topic}");
            return;
        }
        let Some(rest) = topic.strip_prefix(&format!("{}/", self.base())) else {
            return;
        };
        if let Some(request) = rest.strip_prefix("bridge/request/") {
            if self.cfg.log_commands {
                info!("MQTT ← {topic} {}", String::from_utf8_lossy(payload));
            }
            self.request(request, payload);
            return;
        }
        let mut parts = rest.splitn(3, '/');
        let (Some(name), Some(verb @ ("set" | "get"))) = (parts.next(), parts.next()) else {
            return;
        };
        let text = String::from_utf8_lossy(payload);
        if self.cfg.log_commands {
            info!("MQTT ← {topic} {text}");
        }
        // `<name>/set/<key>` carries a bare value; `<name>/set` a JSON object
        let command: Map<String, Json> = match parts.next() {
            Some(key) => {
                let value = serde_json::from_str(&text).unwrap_or_else(|_| Json::String(text.trim().to_owned()));
                Map::from_iter([(key.to_owned(), value)])
            }
            None => match serde_json::from_str::<Json>(&text) {
                Ok(Json::Object(map)) => map,
                _ => {
                    warn!("MQTT {topic}: expected a JSON object, got {text}");
                    return;
                }
            },
        };
        let hub = self.hub.clone();
        let name = name.to_owned();
        let log = self.cfg.log_commands;
        let get_verb = verb == "get";
        let verb = verb.to_owned();
        // Commands may wait for a sleepy device: never hold up the bridge
        tokio::spawn(async move {
            let started = std::time::Instant::now();
            let result = if get_verb {
                get(&hub, &name, command.keys().cloned().collect()).await
            } else {
                apply(&hub, &name, command).await
            };
            match result {
                Ok(()) if log => info!("MQTT {name}/{verb} done in {} ms", started.elapsed().as_millis()),
                Ok(()) => {}
                Err(e) => warn!("MQTT {name}/{verb}: {e:#}"),
            }
        });
    }
}

fn common_fields(config: &mut Map<String, Json>, cfg: &MqttSettings, state_topic: &str) {
    config.insert("state_topic".into(), json!(state_topic));
    config.insert("availability_topic".into(), json!(format!("{}/bridge/state", cfg.base_topic)));
    config.insert("availability_template".into(), json!("{{ value_json.state }}"));
    config.insert("origin".into(), json!({"name": "zhub", "sw_version": env!("CARGO_PKG_VERSION")}));
}

// Tuya uses an unsuffixed command on EP1 and channel-specific reports.
// Keep the UI's writable EP1 value and MQTT discovery tied to the same state.
fn first_relay_memory(view: &DeviceView) -> Option<&str> {
    let field = view.features.iter().find(|f| f.endpoint == Some(1)
        && matches!(f.key.as_str(), "power_on_behavior" | "power_outage_memory")
        && matches!(f.source, Source::Attr { cluster: 6, attr: 0x8002, ty: 0x30, .. }))?;
    let key = field.key.as_str();
    view.features.iter().any(|f| f.endpoint == Some(2) && f.key.strip_suffix("_l2") == Some(key)
        && matches!(f.source, Source::Attr { cluster: 6, attr: 0x8002, ty: 0x30,
            write: crate::devices::Write::ReportOnly, .. })).then_some(key)
}

/// The device's state, with Zigbee2MQTT's names for light state and brightness. The last
/// action goes to its own topic, not into the retained state.
pub fn device_payload(view: &DeviceView) -> Json {
    let mut out: Map<String, Json> = view.device.state.iter().filter(|(k, _)| *k != "action").map(|(k, v)| (k.clone(), v.clone())).collect();
    if let Some(key) = first_relay_memory(view)
        && let Some(value) = out.remove(key)
    {
        out.insert(format!("{key}_l1"), value);
    }
    if view.ota_supported && !out.contains_key("update") {
        out.insert("update".into(),json!({"state":"idle","installed_version":view.device.ota_file_version}));
    }
    if let Some(on) = view.device.state.get("on").and_then(Json::as_bool) {
        out.insert("state".into(), json!(if on { "ON" } else { "OFF" }));
    }
    if let Some(level) = view.device.state.get("level") {
        out.insert("brightness".into(), level.clone());
    }
    if view.device.state.contains_key("color_temp") && !out.contains_key("color_mode")
        && view.device.options.get("color_sync").and_then(Json::as_bool) != Some(false)
    {
        out.insert("color_mode".into(), json!("color_temp"));
    }
    if let Some(value) = out.get_mut("color_temp_startup")
        && *value == "previous"
    {
        *value = json!(65535);
    }
    if let Some(flags) = out.get("color_options").and_then(Json::as_f64) {
        out.insert("color_options".into(),json!({"execute_if_off":(flags as u8 & 1)!=0}));
    }
    if crate::devices::catalog::ikea_restore_on_announce(&view.device) || crate::devices::philips::has_effect(&view.features) {
        let level_config: Map<String, Json> = IKEA_LEVEL_CONFIG_KEYS.iter().copied()
            .filter_map(|key| out.get(key).cloned().map(|value| (key.to_owned(), value))).collect();
        if !level_config.is_empty() {
            out.insert("level_config".into(), Json::Object(level_config));
        }
    }
    for (key, value) in &mut out {
        if let Some((on, off)) = binary_words(key, Some(&view.device))
            && let Some(b) = value.as_bool()
        {
            *value = json!(if b { on } else { off });
        }
    }
    if view.device.model.as_deref() == Some("TRVZB") {
        for (key, alias) in [("temperature", "local_temperature"), ("setpoint", "occupied_heating_setpoint"),
            ("temperature_calibration", "local_temperature_calibration")] {
            if let Some(value) = view.device.state.get(key) {
                out.insert(alias.into(), value.clone());
            }
        }
    }
    // Zigbee2MQTT's thermostat names
    if let Some(setpoint) = view.device.state.get("setpoint") {
        out.insert("current_heating_setpoint".into(), setpoint.clone());
    }
    if let Some(heating) = view.device.state.get("heating").and_then(Json::as_bool) {
        out.insert("running_state".into(), json!(if heating { "heat" } else { "idle" }));
    }
    // Zigbee2MQTT's SONOFF schedule names: weekly_schedule_<day> in text form
    if let Some(days) = out.remove("weekly_schedule").as_ref().and_then(Json::as_object) {
        for (day, slots) in days {
            if let Some(text) = crate::thermostat::day_to_z2m(slots) {
                out.insert(format!("weekly_schedule_{day}"), json!(text));
            }
        }
    }
    if let Some(lqi) = view.device.lqi {
        out.insert("linkquality".into(), json!(lqi));
    }
    if let Some(seen) = view.device.last_seen {
        out.insert("last_seen".into(), json!(seen * 1000));
    }
    Json::Object(out)
}

/// A group's state follows its members (any on, the brightest level, the first color
/// temperature); the light config when a member is a light
fn group_payload(group: &Group, devices: &[DeviceView]) -> (Json, Option<Map<String, Json>>) {
    let members: Vec<&DeviceView> = group.members.iter().filter_map(|m| devices.iter().find(|d| d.device.ieee == m.ieee)).collect();
    let has = |key: &str| members.iter().filter(|m| m.features.iter().any(|f| f.key == key)).copied().collect::<Vec<_>>();
    let mut out = Map::new();
    let lights = has("on");
    if lights.is_empty() {
        return (Json::Object(out), None);
    }
    let on = lights.iter().any(|m| m.device.state.get("on").and_then(Json::as_bool) == Some(true));
    out.insert("state".into(), json!(if on { "ON" } else { "OFF" }));
    let levels = has("level");
    if let Some(level) = levels.iter().filter_map(|m| m.device.state.get("level").and_then(Json::as_f64)).reduce(f64::max) {
        out.insert("brightness".into(), json!(level));
    }
    let temps = has("color_temp");
    if let Some(ct) = temps.iter().find_map(|m| m.device.state.get("color_temp").cloned()) {
        out.insert("color_temp".into(), ct);
        out.insert("color_mode".into(), json!("color_temp"));
    }
    let mut light = Map::new();
    light.insert("schema".into(), json!("json"));
    if !levels.is_empty() {
        light.insert("brightness".into(), json!(true));
        light.insert("brightness_scale".into(), json!(254));
    }
    if temps.is_empty() {
        light.insert("supported_color_modes".into(), json!([if levels.is_empty() { "onoff" } else { "brightness" }]));
    } else {
        let ranges: Vec<(Option<f64>, Option<f64>)> = temps
            .iter()
            .filter_map(|m| m.features.iter().find(|f| f.key == "color_temp").map(|f| f.range(&m.device)))
            .collect();
        let min = ranges.iter().filter_map(|r| r.0).fold(f64::MIN, f64::max);
        let max = ranges.iter().filter_map(|r| r.1).fold(f64::MAX, f64::min);
        light.insert("supported_color_modes".into(), json!(["color_temp"]));
        if min > f64::MIN && max < f64::MAX {
            light.insert("min_mireds".into(), json!(min));
            light.insert("max_mireds".into(), json!(max));
        }
    }
    (Json::Object(out), Some(light))
}

fn device_config_topic(cfg: &MqttSettings, component: &str, ieee: &str, object: &str) -> String {
    format!("{}/{component}/zhub_{ieee}/{object}/config", cfg.discovery_prefix)
}

fn group_config_topic(cfg: &MqttSettings, id: u16) -> String {
    format!("{}/light/zhub_group_{id}/light/config", cfg.discovery_prefix)
}

/// Home Assistant entities for a device: a light or climate entity for its card, the
/// other features one entity each, and a trigger per action
fn device_discovery(view: &DeviceView, cfg: &MqttSettings, state_topic: &str) -> BTreeMap<String, Json> {
    let mut configs = BTreeMap::new();
    let ieee = view.device.ieee.replace(':', "");
    let command_topic = format!("{state_topic}/set");
    let mut device = json!({
        "identifiers": [format!("zhub_{ieee}")],
        "name": view.device.name,
        "manufacturer": view.definition.as_ref().map_or(view.device.manufacturer.as_deref().unwrap_or_default(), |d| d.vendor.as_str()),
    });
    // Home Assistant requires strings for optional device metadata; null rejects
    // every entity and trigger using this device, including the primary light.
    if let Some(model) = &view.device.model {
        device["model"] = json!(model);
    }
    if let Some(firmware) = &view.device.firmware {
        device["sw_version"] = json!(firmware);
    }
    let feature = |key: &str| view.features.iter().find(|f| f.key == key);
    let mut covered: &[&str] = &[];
    let mut triggers = Vec::new();
    let mut add = |component: &str, object: &str, mut config: Map<String, Json>| {
        config.insert("unique_id".into(), json!(format!("zhub_{ieee}_{object}")));
        config.insert("device".into(), device.clone());
        common_fields(&mut config, cfg, state_topic);
        // Available while both the bridge and the device are
        config.remove("availability_topic");
        config.remove("availability_template");
        config.insert("availability_mode".into(), json!("all"));
        config.insert(
            "availability".into(),
            json!([
                {"topic": format!("{}/bridge/state", cfg.base_topic), "value_template": "{{ value_json.state }}"},
                {"topic": format!("{state_topic}/availability"), "value_template": "{{ value_json.state }}"},
            ]),
        );
        configs.insert(device_config_topic(cfg, component, &ieee, object), Json::Object(config));
    };

    if view.card == Card::Light && feature("on").is_some_and(writable) {
        covered = LIGHT_KEYS;
        let mut light = Map::new();
        light.insert("name".into(), Json::Null);
        light.insert("schema".into(), json!("json"));
        light.insert("command_topic".into(), json!(command_topic));
        if feature("level").is_some() {
            light.insert("brightness".into(), json!(true));
            light.insert("brightness_scale".into(), json!(254));
        }
        match feature("color_temp") {
            Some(ct) => {
                let (min, max) = ct.range(&view.device);
                light.insert("supported_color_modes".into(), json!(["color_temp"]));
                if let (Some(min), Some(max)) = (min, max) {
                    light.insert("min_mireds".into(), json!(min));
                    light.insert("max_mireds".into(), json!(max));
                }
            }
            None => {
                let mode = if feature("level").is_some() { "brightness" } else { "onoff" };
                light.insert("supported_color_modes".into(), json!([mode]));
            }
        }
        add("light", "light", light);
    }

    if view.card == Card::Thermostat
        && let Some(setpoint) = feature("setpoint")
    {
        covered = CLIMATE_KEYS;
        let mut climate = Map::new();
        climate.insert("name".into(), Json::Null);
        climate.insert("temperature_unit".into(), json!("C"));
        climate.insert("current_temperature_topic".into(), json!(state_topic));
        climate.insert("current_temperature_template".into(), json!("{{ value_json.temperature }}"));
        climate.insert("temperature_state_topic".into(), json!(state_topic));
        climate.insert("temperature_state_template".into(), json!("{{ value_json.setpoint }}"));
        climate.insert("temperature_command_topic".into(), json!(command_topic));
        climate.insert("temperature_command_template".into(), json!(r#"{"setpoint": {{ value }}}"#));
        if let Kind::Numeric { min, max, step, .. } = &setpoint.kind {
            let (lo, hi) = setpoint.range(&view.device);
            if let Some(v) = lo.or(*min) {
                climate.insert("min_temp".into(), json!(v));
            }
            if let Some(v) = hi.or(*max) {
                climate.insert("max_temp".into(), json!(v));
            }
            if let Some(v) = *step {
                climate.insert("temp_step".into(), json!(v));
                climate.insert("precision".into(), json!(if v < 1.0 { 0.1 } else { 1.0 }));
            }
        }
        if let Some(Feature {
            kind: Kind::Enum { values },
            ..
        }) = feature("system_mode")
        {
            let modes: Vec<&str> = values.iter().filter(|v| HA_MODES.contains(v)).collect();
            if !modes.is_empty() {
                climate.insert("modes".into(), json!(modes));
                climate.insert("mode_state_topic".into(), json!(state_topic));
                climate.insert("mode_state_template".into(), json!("{{ value_json.system_mode }}"));
                climate.insert("mode_command_topic".into(), json!(command_topic));
                climate.insert("mode_command_template".into(), json!(r#"{"system_mode": "{{ value }}"}"#));
            }
        }
        if feature("heating").is_some() {
            climate.insert("action_topic".into(), json!(state_topic));
            climate.insert("action_template".into(), json!("{{ 'heating' if value_json.heating else 'idle' }}"));
        }
        add("climate", "climate", climate);
    }

    let memory = first_relay_memory(view);
    for f in view.features.iter() {
        if covered.contains(&f.key.as_str()) || f.place == Place::Hidden {
            continue;
        }
        let value = if memory == Some(f.key.as_str()) {
            format!("value_json.{}_l1", f.key)
        } else {
            format!("value_json.{}", f.key)
        };
        // A binary feature's truth, for those published as words
        let truthy = binary_words(f.key.as_str(), Some(&view.device)).map_or(value.clone(), |(on, _)| format!("{value} == '{on}'"));
        let mut config = Map::new();
        config.insert("name".into(), json!(f.label));
        config.insert("object_id".into(), json!(format!("{}_{}", topic_name(&view.device.name), f.key)));
        match f.place {
            Place::Config => {
                config.insert("entity_category".into(), json!("config"));
            }
            Place::Diagnostic => {
                config.insert("entity_category".into(), json!("diagnostic"));
            }
            Place::Card | Place::Hidden => {}
        }
        match (&f.kind, f.access, &f.source) {
            (_, _, Source::Actions(_) | Source::RemoteOnOff(_)) => {
                let Kind::Enum { values } = &f.kind else { continue };
                for action in values.iter() {
                    let mut trigger = Map::new();
                    trigger.insert("automation_type".into(), json!("trigger"));
                    trigger.insert("type".into(), json!("action"));
                    trigger.insert("subtype".into(), json!(action));
                    trigger.insert("payload".into(), json!(action));
                    trigger.insert("topic".into(), json!(format!("{state_topic}/action")));
                    trigger.insert("device".into(), device.clone());
                    triggers.push((
                        format!("{}/device_automation/zhub_{ieee}/action_{action}/config", cfg.discovery_prefix),
                        Json::Object(trigger),
                    ));
                }
                continue;
            }
            (Kind::Numeric { unit, min, max, step, .. }, Access::ReadWrite | Access::Write, _) => {
                let (lo, hi) = f.range(&view.device);
                config.insert("value_template".into(), json!(format!("{{{{ {value} }}}}")));
                config.insert("command_topic".into(), json!(command_topic));
                config.insert("command_template".into(), json!(format!(r#"{{"{}": {{{{ value }}}}}}"#, f.key)));
                config.insert("mode".into(), json!("box"));
                config.insert("min".into(), json!(lo.or(*min).unwrap_or(-1e6)));
                config.insert("max".into(), json!(hi.or(*max).unwrap_or(1e6)));
                config.insert("step".into(), json!(step.unwrap_or(1.0)));
                if !unit.is_empty() {
                    config.insert("unit_of_measurement".into(), json!(unit));
                }
                add("number", f.key.as_str(), config);
            }
            (Kind::Numeric { unit, .. }, _, _) => {
                config.insert("value_template".into(), json!(format!("{{{{ {value} }}}}")));
                if !unit.is_empty() {
                    config.insert("unit_of_measurement".into(), json!(unit));
                }
                let class = match f.key.as_str() {
                    "temperature" => Some("temperature"),
                    "humidity" => Some("humidity"),
                    "illuminance" => Some("illuminance"),
                    "battery" => Some("battery"),
                    "voltage" => Some("voltage"),
                    "power" => Some("power"),
                    "current" => Some("current"),
                    "energy" => Some("energy"),
                    _ => None,
                };
                if let Some(class) = class {
                    config.insert("device_class".into(), json!(class));
                    let state_class = if f.key == "energy" {
                        "total_increasing"
                    } else {
                        "measurement"
                    };
                    config.insert("state_class".into(), json!(state_class));
                }
                add("sensor", f.key.as_str(), config);
            }
            (Kind::Binary, Access::ReadWrite, _) => {
                if view.card == Card::Outlet && f.key == "on" {
                    config.insert("device_class".into(), json!("outlet"));
                }
                config.insert("value_template".into(), json!(format!("{{{{ 'ON' if {truthy} else 'OFF' }}}}")));
                config.insert("command_topic".into(), json!(command_topic));
                config.insert("payload_on".into(), json!(format!(r#"{{"{}": true}}"#, f.key)));
                config.insert("payload_off".into(), json!(format!(r#"{{"{}": false}}"#, f.key)));
                config.insert("state_on".into(), json!("ON"));
                config.insert("state_off".into(), json!("OFF"));
                add("switch", f.key.as_str(), config);
            }
            (Kind::Binary, _, _) => {
                config.insert("value_template".into(), json!(format!("{{{{ 'ON' if {truthy} else 'OFF' }}}}")));
                if let Some(class) = match f.key.as_str() {
                    "battery_low" => Some("battery"),
                    "presence" => Some("occupancy"),
                    _ => None,
                } {
                    config.insert("device_class".into(), json!(class));
                }
                add("binary_sensor", f.key.as_str(), config);
            }
            (Kind::Enum { values }, Access::Write, _) if values.len() == 1 => {
                config.insert("command_topic".into(), json!(command_topic));
                config.insert("payload_press".into(), json!(format!(r#"{{"{}": "{}"}}"#, f.key, values.iter().next().unwrap())));
                add("button", f.key.as_str(), config);
            }
            (Kind::Enum { values }, Access::ReadWrite | Access::Write, _) => {
                config.insert("options".into(), json!(values));
                config.insert("command_topic".into(), json!(command_topic));
                config.insert("command_template".into(), json!(format!(r#"{{"{}": "{{{{ value }}}}"}}"#, f.key)));
                if f.access == Access::ReadWrite {
                    config.insert("value_template".into(), json!(format!("{{{{ {value} }}}}")));
                } else {
                    config.insert("optimistic".into(), json!(true));
                }
                add("select", f.key.as_str(), config);
            }
            (Kind::Enum { .. } | Kind::Text, _, _) => {
                config.insert("value_template".into(), json!(format!("{{{{ {value} }}}}")));
                add("sensor", f.key.as_str(), config);
            }
            // Schedules are edited in the hub's UI
            (Kind::Schedule { .. } | Kind::WeeklySchedule { .. }, _, _) => {}
        }
    }
    configs.extend(triggers);
    configs
}

/// Zigbee2MQTT's device options a device takes (`definition.options`): the transition for
/// lights; tools offer a duration when it is there
pub fn options(view: &DeviceView) -> Vec<Json> {
    let light = view.features.iter().any(|f| f.key == "level" || f.key == "color_temp");
    if !light {
        return Vec::new();
    }
    vec![json!({
        "type": "numeric",
        "name": "transition",
        "property": "transition",
        "label": "Transition",
        "access": 2,
        "value_min": 0,
        "unit": "s",
        "description": "Controls the transition time (in seconds) of on/off, brightness, color temperature (if applicable) and color (if applicable) changes. Defaults to `0` (no transition).",
    })]
}

fn expose_color_temperature(range: (Option<f64>, Option<f64>), startup: bool) -> Vec<Json> {
    let (min, max) = range;
    let mut presets = Vec::with_capacity(6);
    if let Some(min) = min {
        presets.push(json!({"name": "coolest", "value": min, "description": "Coolest temperature supported"}));
    }
    for (name, value, description) in crate::devices::common::COLOR_TEMP_PRESETS {
        if min.is_none_or(|low| value >= low) && max.is_none_or(|high| value <= high) {
            presets.push(json!({"name": name, "value": value, "description": description}));
        }
    }
    if let Some(max) = max {
        presets.push(json!({"name": "warmest", "value": max, "description": "Warmest temperature supported"}));
    }
    if startup {
        presets.push(json!({"name": "previous", "value": 65535, "description": "Restore previous color_temp on cold power on"}));
    }
    presets
}

// These devices publish BatteryPercentageRemaining through reporting.
// Keep raw attribute reads available for commissioning and diagnostics.
fn state_only_battery(device: &crate::store::Device, feature: &Feature) -> bool {
    feature.key == "battery"
        && matches!(device.model.as_deref(), Some("RDM001" | "RDM004" | "9290030171" | "TRVZB"))
        && matches!(feature.source, Source::Attr {
            cluster: crate::zcl::cluster::POWER_CONFIG, attr: 0x0021, manufacturer: None, ..
        })
}

/// Zigbee2MQTT's `exposes` for a device: lights and thermostats as composites with
/// Zigbee2MQTT's property names, the other features under their own names
pub fn exposes(view: &DeviceView) -> Vec<Json> {
    let legacy_ias = view.features.iter().any(|f| matches!(f.source, Source::Attr {
        conv: crate::devices::Conv::IasNotificationBit { power_config_alarm: true, .. }, ..
    }));
    let feature = |key: &str| view.features.iter().find(|f| f.key == key);
    let access = |f: &Feature| match f.access {
        Access::Read if state_only_battery(&view.device, f) => 1,
        Access::Read if matches!(f.source, Source::Attr {write: crate::devices::Write::ReportOnly, ..}) => 1,
        Access::Read if view.device.model.as_deref() == Some("TRVZB") &&
            matches!(f.source, Source::Attr { cluster: 0x0201 | 0xfc11, .. }) => 5,
        Access::Read if legacy_ias && matches!(f.source, Source::Attr {
            cluster: crate::zcl::cluster::POWER_CONFIG, attr: 0x0020 | 0x0021, ..
        }) => 1,
        Access::Read if matches!(f.source,
            Source::Attr { cluster: crate::zcl::cluster::POWER_CONFIG, attr: 0x0020 | 0x0021, .. }
            | Source::Attr { conv: crate::devices::Conv::Meter { .. }, .. }
            | Source::Attr { cluster: 0x0400 | 0x0402 | 0x0403 | 0x0405 | 0x0406 | 0x0408, attr: 0, .. }) => 5,
        Access::Read => 1,
        Access::Write => 2,
        Access::ReadWrite if tuya_single_relay(&view.device, f) &&
            !crate::devices::catalog::tuya_state_report_only(&view.device) => 7,
        Access::ReadWrite if matches!(f.source, Source::Tuya { .. }) => 3,
        Access::ReadWrite => 7,
    };
    let numeric = |f: &Feature, name: &str| {
        let mut e = json!({"type": "numeric", "name": name, "property": name, "label": f.label, "access": access(f)});
        if let Kind::Numeric { unit, step, .. } = &f.kind {
            let (mut min, mut max) = f.range(&view.device);
            if name == "battery" && unit.as_str() == "%" {
                min = min.or(Some(0.0));
                max = max.or(Some(100.0));
            }
            if let Some(min) = min {
                e["value_min"] = json!(min);
            }
            if let Some(max) = max {
                e["value_max"] = json!(max);
            }
            // The light slider snaps locally. Zigbee2MQTT does not advertise
            // that UI step as a constraint on these MQTT properties.
            // This radar's integer wire encoding is a UI step, absent from
            // its upstream expose. Keep the internal step for command rounding.
            let implicit_radar_step = name == "fading_time"
                && view.device.manufacturer.as_deref() == Some("_TZE284_gnpflcoq")
                && matches!(f.source, Source::Tuya { dp: 12, .. });
            if let Some(step) = step
                && !implicit_radar_step
                && !matches!(name, "brightness" | "color_temp" | "color_temp_startup")
            {
                e["value_step"] = json!(step);
            }
            if matches!(name, "color_temp" | "color_temp_startup") {
                e["presets"] = json!(expose_color_temperature((min, max), name == "color_temp_startup"));
            } else if let crate::devices::Presets::Catalog(presets) = &f.presets {
                e["presets"] = json!(presets);
            }
            if !unit.is_empty() {
                e["unit"] = if name == "temporary_mode_duration" && unit.as_str() == "min" { json!("minutes") } else { json!(unit) };
            }
        }
        e
    };
    let mut out = Vec::new();
    let mut covered: Vec<&str> = Vec::new();
    if view.card == Card::Light
        && let Some(on) = feature("on")
    {
        let mut features = vec![json!({
            "type": "binary", "name": "state", "property": "state", "label": "State", "access": access(on),
            "value_on": "ON", "value_off": "OFF", "value_toggle": "TOGGLE",
        })];
        if let Some(f) = feature("level") {
            let mut e = numeric(f, "brightness");
            e["value_min"] = json!(0);
            e["value_max"] = json!(254);
            features.push(e);
        }
        if let Some(f) = feature("color_temp") {
            features.push(numeric(f, "color_temp"));
        }
        let cap = crate::light_color::Capabilities::from_features(&view.features);
        for (available,name,axes) in [(cap.xy,"color_xy",["x","y"]),(cap.hs,"color_hs",["hue","saturation"])] {
            if available {
                features.push(json!({"type":"composite","name":name,"property":"color","access":7,
                    "features":axes.map(|axis| json!({"type":"numeric","name":axis,"property":axis,"access":7}))}));
            }
        }
        out.push(json!({"type": "light", "features": features}));
        covered.extend(LIGHT_KEYS);
    }
    if let Some(setpoint) = feature("setpoint") {
        // The measured temperature stays a feature of its own (`temperature`)
        let mut features = vec![numeric(setpoint, "current_heating_setpoint")];
        if view.device.model.as_deref() == Some("TRVZB") {
            features.push(numeric(setpoint, "occupied_heating_setpoint"));
            for (key, alias) in [("temperature", "local_temperature"), ("temperature_calibration", "local_temperature_calibration")] {
                if let Some(f) = feature(key) {
                    features.push(numeric(f, alias));
                }
            }
        }
        if let Some(f) = feature("system_mode")
            && let Kind::Enum { values } = &f.kind
        {
            features.push(json!({"type": "enum", "name": "system_mode", "property": "system_mode", "label": f.label, "access": access(f), "values": values}));
            covered.push("system_mode");
        }
        if let Some(heating) = feature("heating") {
            features.push(json!({"type": "enum", "name": "running_state", "property": "running_state", "label": "Running state", "access": access(heating), "values": ["idle", "heat"]}));
            covered.push("heating");
        }
        out.push(json!({"type": "climate", "features": features}));
        covered.push("setpoint");
    }
    if crate::devices::catalog::ikea_restore_on_announce(&view.device) {
        let mut settings = Vec::new();
        for key in IKEA_LEVEL_CONFIG_KEYS.iter().copied() {
            let Some(f) = feature(key) else { continue };
            let entry = match f.kind {
                Kind::Binary => json!({"type":"binary","name":key,"property":key,"label":f.label,"access":access(f),
                    "value_on":true,"value_off":false}),
                Kind::Numeric { .. } => {
                    let mut entry = numeric(f, key);
                    if let Some(fields) = entry.as_object_mut() {
                        fields.remove("value_step");
                    }
                    entry["presets"] = json!(f.presets.native().iter().map(|preset| json!({
                        "name":preset.name,"value":preset.name,"description":preset.description,
                    })).collect::<Vec<_>>());
                    entry
                }
                _ => continue,
            };
            settings.push(entry);
        }
        if !settings.is_empty() {
            out.push(json!({"type":"composite","name":"level_config","property":"level_config","access":7,"features":settings}));
        }
        if feature("color_options").is_some() {
            covered.push("color_options");
            out.push(json!({"type":"composite","name":"color_options","property":"color_options","access":7,
                "category":"config","features":[{"type":"binary","name":"execute_if_off","property":"execute_if_off",
                    "access":2,"value_on":true,"value_off":false}]}));
        }
    }
    let philips2 = view.device.endpoint_with(crate::devices::philips::HUE_EFFECT_CLUSTER).is_some()
        && crate::devices::philips::has_effect(&view.features);
    if philips2 {
        out.extend([
            json!({"type":"numeric","name":"effect_speed","property":"effect_speed","label":"Effect speed","access":3,
                "value_min":0,"value_max":1,"value_step":0.01,"description":"Animation speed for the active effect (0=slowest, 1=fastest)"}),
            json!({"type":"text","name":"effect_color","property":"effect_color","label":"Effect color","access":2,
                "description":"Set the base color of the active effect (RGB hex, XY or HS)"}),
        ]);
    }
    if philips2 && feature("gradient").is_some() {
        covered.push("gradient");
        out.extend([
            json!({"type":"list","name":"gradient","property":"gradient","label":"Gradient","access":7,
                "length_min":1,"length_max":9,"item_type":{"name":"hex","type":"text","access":7}}),
            json!({"type":"enum","name":"gradient_style","property":"gradient_style","label":"Gradient style","access":7,
                "values":crate::devices::philips::GRADIENT_STYLES}),
            json!({"type":"numeric","name":"gradient_scale","property":"gradient_scale","label":"Gradient scale","access":2,
                "value_min":0,"value_max":31,"value_step":0.125}),
            json!({"type":"numeric","name":"gradient_offset","property":"gradient_offset","label":"Gradient offset","access":2,
                "value_min":0,"value_max":31,"value_step":0.125}),
        ]);
    }
    for f in view.features.iter().filter(|f|
        !covered.contains(&f.key.as_str()) &&
        !(f.place == Place::Hidden && (legacy_ias || matches!(f.source, Source::Tuya { .. })))
    ) {
        let base = |kind: &str| json!({"type": kind, "name": f.key, "property": f.key, "label": f.label, "access": access(f)});
        let mut expose = match &f.kind {
            Kind::Numeric { .. } => numeric(f, f.key.as_str()),
            Kind::Binary => {
                let endpoint = if f.endpoint.is_some() && matches!(f.source, Source::Attr { write: crate::devices::Write::OnOff, .. }) {
                    f.key.strip_prefix("state_")
                } else {
                    relay_channel(f.key.as_str())
                };
                if let Some(endpoint) = endpoint && f.access == Access::ReadWrite {
                    let mut state = json!({"type":"binary","name":"state","property":f.key,"label":f.label,
                        "access":access(f),"value_on":"ON","value_off":"OFF"});
                    if matches!(f.source, Source::Attr { write: crate::devices::Write::OnOff, .. })
                        || tuya_relay_toggle(&view.device, f) {
                        state["value_toggle"] = json!("TOGGLE");
                    }
                    out.push(json!({"type":"switch","endpoint":endpoint,"features":[state]}));
                    continue;
                }
                let mut e = base("binary");
                let (on, off) = if matches!(f.source, Source::Attr { write: crate::devices::Write::OnOff, .. }) {
                    if f.key == "on" {
                        e["name"] = json!("state");
                        e["property"] = json!("state");
                    }
                    e["value_toggle"] = json!("TOGGLE");
                    (json!("ON"), json!("OFF"))
                } else if f.key == "contact" {
                    (json!(false), json!(true))
                } else if tuya_switch(f) {
                    if f.key == "on" {
                        e["name"] = json!("state");
                        e["property"] = json!("state");
                    }
                    if tuya_single_relay(&view.device, f) {
                        e["value_toggle"] = json!("TOGGLE");
                    }
                    (json!("ON"), json!("OFF"))
                } else {
                    binary_words(f.key.as_str(), Some(&view.device)).map_or((json!(true), json!(false)), |(on, off)| (json!(on), json!(off)))
                };
                e["value_on"] = on;
                e["value_off"] = off;
                e
            }
            Kind::Enum { values } => {
                let mut e = base("enum");
                e["values"] = json!(values);
                e
            }
            Kind::Text => base("text"),
            // Zigbee2MQTT's SONOFF schedule: one text per day, set only (the valve cannot
            // report it; the state holds what was saved)
            Kind::WeeklySchedule { .. } => {
                for day in crate::thermostat::DAYS {
                    let name = format!("weekly_schedule_{day}");
                    out.push(json!({"type": "text", "name": name, "property": name, "label": format!("Weekly schedule {day}"),
                        "access": 3, "category": "config", "description": f.description}));
                }
                continue;
            }
            // Edited in the hub's UI
            Kind::Schedule { .. } => continue,
        };
        if (philips2 && f.key == "effect") || (f.key == "countdown" && crate::devices::catalog::countdown_state_set(&view.device)) {
            expose["access"] = json!(3);
        }
        if !f.description.is_empty() {
            expose["description"] = json!(f.description);
        }
        if matches!(f.source, Source::Attr { .. }) && f.endpoint.is_some() && f.access == Access::ReadWrite
            && let Some((name, endpoint)) = ["power_on_behavior", "switch_mode", "countdown"].into_iter().find_map(|name|
                f.key.strip_prefix(name)?.strip_prefix('_').map(|ep| (name,ep)))
        {
            expose["name"] = json!(name);
            expose["endpoint"] = json!(endpoint);
        }
        if matches!(f.source, Source::Tuya { .. }) && f.access == Access::ReadWrite {
            if let Some((name, endpoint)) = relay_option(f.key.as_str()) {
                expose["name"] = json!(name);
                expose["endpoint"] = json!(endpoint);
                expose["access"] = json!(3);
            } else if f.key == "power_on_behavior" {
                expose["access"] = json!(3);
            }
        }
        out.push(expose);
    }
    out.push(json!({"type": "numeric", "name": "linkquality", "property": "linkquality", "label": "Linkquality", "access": 1, "unit": "lqi", "value_min": 0, "value_max": 255}));
    out
}

fn writable(f: &Feature) -> bool {
    f.access != Access::Read
}

/// Removes obsolete state and discovery topics that follow zhub's topic shapes.
fn stale_topics(retained: &[String], cfg: &MqttSettings, names: &HashSet<String>, configs: &HashSet<String>) -> Vec<String> {
    let base = format!("{}/", cfg.base_topic);
    let prefix = format!("{}/", cfg.discovery_prefix);
    let mut stale: Vec<String> = retained
        .iter()
        .filter(|topic| {
            if let Some(rest) = topic.strip_prefix(&base) {
                let name = rest.strip_suffix("/availability").unwrap_or(rest);
                return !name.is_empty() && !name.contains('/') && name != "bridge" && !names.contains(name);
            }
            if let Some(rest) = topic.strip_prefix(&prefix) {
                // <component>/<node>/<object>/config
                let parts: Vec<&str> = rest.split('/').collect();
                return parts.len() == 4
                    && parts[3] == "config"
                    && parts[1].starts_with("zhub_")
                    && !configs.contains(topic.as_str());
            }
            false
        })
        .cloned()
        .collect();
    stale.sort();
    stale
}

/// Removes the retained messages nobody owns (renames while the broker was unreachable,
/// devices removed meanwhile); returns the topics removed. Zigbee2MQTT has no such tool.
pub async fn clean_stale(hub: &Arc<Hub>) -> anyhow::Result<Vec<String>> {
    let cfg = hub.mqtt_settings().borrow().clone();
    anyhow::ensure!(cfg.enabled, "MQTT is off");
    let id = hub.hub_ieee().replace(':', "");
    let mut options = MqttOptions::new(format!("zhub-{id}-cleanup"), cfg.host.trim(), cfg.port);
    options.set_keep_alive(Duration::from_secs(30));
    options.set_max_packet_size(256 * 1024, 256 * 1024);
    if !cfg.username.is_empty() {
        options.set_credentials(cfg.username.clone(), cfg.password.clone().unwrap_or_default());
    }
    let (client, mut eventloop) = AsyncClient::new(options, 64);
    client.subscribe(format!("{}/#", cfg.base_topic), QoS::AtLeastOnce).await?;
    client.subscribe(format!("{}/+/+/+/config", cfg.discovery_prefix), QoS::AtLeastOnce).await?;
    // Retained messages arrive right after the subscription; a quiet second ends them
    let mut retained = Vec::new();
    let mut subscribed = 0;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let wait = if subscribed < 2 { deadline } else { tokio::time::Instant::now() + Duration::from_secs(1) };
        match tokio::time::timeout_at(wait.min(deadline), eventloop.poll()).await {
            Ok(Ok(MqttEvent::Incoming(Incoming::SubAck(_)))) => subscribed += 1,
            Ok(Ok(MqttEvent::Incoming(Incoming::Publish(p)))) if p.retain && !p.payload.is_empty() => retained.push(p.topic),
            Ok(Ok(_)) => {}
            Ok(Err(e)) => anyhow::bail!("cannot reach the broker: {e}"),
            Err(_) if subscribed < 2 => anyhow::bail!("the broker did not answer"),
            Err(_) => break,
        }
    }
    let devices = hub.devices();
    let groups = hub.groups();
    let names: HashSet<String> = devices.iter().map(|d| topic_name(&d.device.name)).chain(groups.iter().map(|g| topic_name(&g.name))).collect();
    let mut configs = HashSet::new();
    if cfg.discovery {
        for device in &devices {
            let topic = format!("{}/{}", cfg.base_topic, topic_name(&device.device.name));
            configs.extend(device_discovery(device, &cfg, &topic).into_keys());
        }
        for group in &groups {
            if group_payload(group, &devices).1.is_some() {
                configs.insert(group_config_topic(&cfg, group.id));
            }
        }
    }
    let stale = stale_topics(&retained, &cfg, &names, &configs);
    // Poll while enqueuing so large cleanups can exceed the client queue capacity.
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(
            async {
                for topic in &stale {
                    client.publish(topic.clone(), QoS::AtLeastOnce, true, Vec::new()).await?;
                }
                Ok::<_, anyhow::Error>(())
            },
            async {
                for _ in &stale {
                    while !matches!(eventloop.poll().await?, MqttEvent::Incoming(Incoming::PubAck(_))) {}
                }
                Ok::<_, anyhow::Error>(())
            },
        )
    })
    .await??;
    for topic in &stale {
        info!("MQTT: removed the stale retained topic {topic}");
    }
    Ok(stale)
}

/// Read the analogous OS and process metrics on Linux. Other hosts can still
/// publish uptime and Zigbee metrics when procfs is unavailable.
fn system_health(uptime: u64) -> (Json, Json) {
    let mut os = json!({});
    let mut process = json!({"uptime_sec": uptime});
    if let Ok(loadavg) = std::fs::read_to_string("/proc/loadavg") {
        let load: Vec<f64> = loadavg.split_whitespace().take(3).filter_map(|value| value.parse().ok()).collect();
        if load.len() == 3 {
            os["load_average"] = json!(load);
        }
    }
    let kib = |text: &str, key: &str| -> Option<f64> {
        text.lines().find_map(|line| line.strip_prefix(key))?.split_whitespace().next()?.parse().ok()
    };
    let meminfo = std::fs::read_to_string("/proc/meminfo").unwrap_or_default();
    let total = kib(&meminfo, "MemTotal:").filter(|&value| value > 0.0);
    let add_memory = |metrics: &mut Json, used: f64| {
        metrics["memory_used_mb"] = json!((used / 1024.0 * 100.0).round() / 100.0);
        if let Some(total) = total {
            metrics["memory_percent"] = json!((used / total * 1_000_000.0).round() / 10_000.0);
        }
    };
    if let (Some(total), Some(free)) = (total, kib(&meminfo, "MemFree:")) {
        add_memory(&mut os, (total - free).max(0.0));
    }
    if let Ok(status) = std::fs::read_to_string("/proc/self/status")
        && let Some(rss) = kib(&status, "VmRSS:")
    {
        add_memory(&mut process, rss);
    }
    (os, process)
}

fn z2m_networkmap_format(kind: &str) -> bool {
    crate::networkmap::FORMATS.contains(&kind)
}

/// Zigbee2MQTT's per-light memory between commands (the level before a fade to off)
static IKEA_COMMANDS: [tokio::sync::Mutex<()>; 32] = [const { tokio::sync::Mutex::const_new(()) }; 32];

static LIGHT_MEMORY: LazyLock<Mutex<HashMap<String, z2m_light::Memory>>> = LazyLock::new(Default::default);

/// What the light converters know of a device or group; `None` without on/off
pub(crate) fn light_target(views: &[&DeviceView], group: bool) -> Option<z2m_light::Target> {
    let with = |key: &str| views.iter().filter(|v| v.features.iter().any(|f| f.key == key)).copied().collect::<Vec<_>>();
    let switches = views.iter().copied().filter(|view| view.features.iter().any(|feature|
        feature.key == "on" && matches!(feature.source, Source::Attr { write: crate::devices::Write::OnOff, .. })
    )).collect::<Vec<_>>();
    if switches.is_empty() {
        return None;
    }
    let levels = with("level");
    let temps = with("color_temp");
    let range = |v: &DeviceView, key: &str| v.features.iter().find(|f| f.key == key).map(|f| f.range(&v.device)).unwrap_or((None, None));
    // A group: on if any member is, the brightest level, the narrowest color range
    let on = switches.iter().filter_map(|v| v.device.state.get("on").and_then(Json::as_bool)).reduce(|a, b| a || b);
    let brightness = levels.iter().filter_map(|v| v.device.state.get("level").and_then(Json::as_f64)).reduce(f64::max);
    let color_temp_min = temps.iter().filter_map(|v| range(v, "color_temp").0).reduce(f64::max);
    let color_temp_max = temps.iter().filter_map(|v| range(v, "color_temp").1).reduce(f64::min);
    let color = views.iter().map(|view| crate::light_color::Capabilities::from_features(&view.features))
        .reduce(|a,b| crate::light_color::Capabilities {xy:a.xy&&b.xy, hs:a.hs&&b.hs,
            enhanced_hue:a.enhanced_hue&&b.enhanced_hue, apply_red_fix:a.apply_red_fix&&b.apply_red_fix,effects:a.effects&&b.effects})
        .unwrap_or_default();
    Some(z2m_light::Target {
        on,
        ikea_light: views.iter().any(|view| {
            view.device.manufacturer.as_deref().is_some_and(|manufacturer| manufacturer.eq_ignore_ascii_case("IKEA of Sweden"))
                || view.definition.as_ref().is_some_and(|definition| definition.vendor.eq_ignore_ascii_case("IKEA"))
        }),
        on_level: match views {
            [view] if !group => view.device.state.get("on_level").and_then(Json::as_f64)
                .filter(|level| (1.0..=254.0).contains(level) && level.fract() == 0.0)
                .map(|level| level as u8),
            _ => None,
        },
        ikea_via_color: !views.is_empty() && views.iter().all(|view| crate::devices::catalog::ikea_via_color(&view.device)),
        ikea_unfreeze: views.iter().any(|view| crate::devices::catalog::ikea_unfreeze(&view.device)),
        suppress_off_transition: views.iter().any(|view| crate::devices::catalog::suppress_off_transition(&view.device)),
        color,
        brightness,
        has_level: !levels.is_empty(),
        has_color_temp: !temps.is_empty(),
        color_temp_min,
        color_temp_max,
        // Zigbee2MQTT's "allEqual": every light starts at level 2 (Hue)
        turns_off_at_brightness1: !levels.is_empty() && levels.iter().all(|v| range(v, "level").0 == Some(2.0)),
        // A device's own option; groups have none
        transition: match views {
            [v] if !group => v.device.options.get("transition").and_then(Json::as_f64),
            _ => None,
        },
    })
}

/// A command from MQTT: the device or group by name (or IEEE address). Light keys run as
/// Zigbee2MQTT's light converters do, the other keys set the hub's features.
pub async fn apply(hub: &Arc<Hub>, name: &str, command: Map<String, Json>) -> anyhow::Result<()> {
    apply_to(hub, ControlTarget::Topic(name), command).await
}

pub enum ControlTarget<'a> {
    Topic(&'a str),
    Device(&'a str),
    Group(u16),
}

impl ControlTarget<'_> {
    fn resolve<'a>(&self, hub: &Hub, devices: &'a [DeviceView]) -> anyhow::Result<(Option<&'a DeviceView>, Option<Group>)> {
        match self {
            Self::Device(ieee) => Ok((Some(devices.iter().find(|d| d.device.ieee == *ieee).context("device not found")?), None)),
            Self::Group(id) => Ok((None, Some(hub.groups().into_iter().find(|g| g.id == *id).context("group not found")?))),
            Self::Topic(name) => {
                let mut matching_devices = devices.iter().filter(|d| topic_name(&d.device.name) == *name || d.device.ieee == *name);
                let mut matching_groups = hub.groups().into_iter().filter(|g| topic_name(&g.name) == *name);
                let device = matching_devices.next();
                let group = matching_groups.next();
                anyhow::ensure!(
                    !(device.is_some() && group.is_some()) && matching_devices.next().is_none() && matching_groups.next().is_none(),
                    "ambiguous MQTT target {name}; rename the device or group"
                );
                Ok((device, group))
            }
        }
    }
}

pub async fn apply_to(hub: &Arc<Hub>, destination: ControlTarget<'_>, mut command: Map<String, Json>) -> anyhow::Result<()> {
    let name = match destination {
        ControlTarget::Topic(name) | ControlTarget::Device(name) => name.to_owned(),
        ControlTarget::Group(id) => format!("group:{id}"),
    };
    let devices = hub.devices();
    let (target, group) = destination.resolve(hub, &devices)?;
    let scene_keys: Vec<_> = command.keys().filter(|k| crate::scenes::KEYS.contains(&k.as_str())).collect();
    if !scene_keys.is_empty() {
        anyhow::ensure!(command.len() == 1, "send one scene operation per MQTT message, without other light commands");
        let scene_target = match (&target, &group) {
            (Some(device), _) => device.device.ieee.clone(),
            (_, Some(group)) => format!("group:{}", group.id),
            _ => anyhow::bail!("no device or group named {name}"),
        };
        return hub.scene_apply(&scene_target, scene_keys[0], &command[scene_keys[0]]).await;
    }
    let (key, members): (String, Vec<&DeviceView>) = match (&target, &group) {
        (Some(d), _) => (d.device.ieee.clone(), vec![*d]),
        (None, Some(g)) => (
            format!("group:{}", g.id),
            g.members.iter().filter_map(|m| devices.iter().find(|d| d.device.ieee == m.ieee)).collect(),
        ),
        (None, None) => anyhow::bail!("no device or group named {name}"),
    };
    // A Tuya countdown must follow the requested relay state, even for OFF.
    // Validate it before sending either command.
    let countdown = if command.get("state").is_some_and(|state| !state.is_null())
        && let Some(device) = target
        && let Some(feature) = device.features.iter().find(|f| f.key == "countdown")
        && let Some(value) = command.remove("countdown")
    {
        Some((device, feature.validate(&device.device, value)?))
    } else {
        None
    };
    let mut relay_countdowns = BTreeMap::new();
    if let Some(device) = target {
        for feature in device.features.iter() {
            let Some(("countdown", channel)) = relay_option(feature.key.as_str()) else { continue };
            let state_key = format!("state_{channel}");
            if matches!(feature.source, Source::Tuya { .. } | Source::Attr { write: crate::devices::Write::TuyaCountdown, .. }) && command.contains_key(&state_key)
                && let Some(value) = command.remove(feature.key.as_str())
            {
                relay_countdowns.insert(state_key, (feature.key.clone(), feature.validate(&device.device, value)?));
            }
        }
    }
    let philips_effect = if let Some(view) = target
        && crate::devices::philips::can_use_native_light(&view.device)
        && let Some(value) = command.get("effect")
        && let Some(feature) = view.features.iter().find(|feature| feature.key == "effect")
    {
        feature.validate(&view.device, value.clone())?;
        crate::devices::philips::effect_message(&command)?.map(|(frame, name, speed)| (view, frame, name, speed))
    } else { None };
    if let Some(view) = target && crate::devices::philips::has_light_profile(&view.device)
        && crate::devices::philips::POWER_ON_KEYS.iter().any(|key| command.contains_key(*key))
    {
        let power: Map<String, Json> = crate::devices::philips::POWER_ON_KEYS.iter().filter_map(|key|
            command.remove(*key).map(|value| ((*key).to_owned(),value))).collect();
        hub.philips_power_on(&view.device.ieee, &power).await?;
    }
    if philips_effect.as_ref().is_some_and(|(_, _, _, speed)| speed.is_some()) {
        command.remove("effect_speed");
    }
    if let Some(view) = target
        && view.device.options.get("hue_native_control").and_then(Json::as_bool) == Some(true)
        && crate::devices::philips::can_use_native_light(&view.device)
        && command.keys().any(|key| crate::devices::philips::ATOMIC_KEYS.contains(&key.as_str()))
        && countdown.is_none()
        && !command.contains_key("on_time")
        && !command.contains_key("off_wait_time")
    {
        anyhow::ensure!(!command.contains_key("color") || crate::light_color::Capabilities::from_features(&view.features).enabled(),
            "device does not advertise color control");
        let limits = view.features.iter().find(|feature| feature.key == "color_temp")
            .map(|feature| feature.range(&view.device)).unwrap_or_default();
        anyhow::ensure!(!(command.contains_key("color_temp") || command.contains_key("color_temp_percent")) || limits != (None, None),
            "device does not advertise color temperature control");
        let native = crate::devices::philips::atomic_light(&command, &view.device, limits)?;
        if !native.frames.is_empty() {
            for frame in native.frames {
                hub.send_philips_command(&view.device.ieee, frame).await?;
            }
            hub.set_state_quiet(&view.device.ieee, native.state);
            hub.republish(&view.device.ieee);
            command.retain(|key, _| !crate::devices::philips::ATOMIC_KEYS.contains(&key.as_str()));
            if native.refresh {
                refresh_philips_state(hub, &view.device.ieee);
            }
        }
    }
    if philips_effect.is_some() {
        command.remove("effect");
    }
    let philips_extras = target.filter(|view| crate::devices::philips::can_use_native_light(&view.device))
        .map(|view| (view, crate::devices::philips::PHILIPS2_KEYS.iter().filter_map(|key|
            command.remove(*key).map(|value| ((*key).to_owned(), value))).collect::<Map<String,Json>>()));
    let light = light_target(&members, group.is_some()).filter(|target| command.keys().any(|k| z2m_light::KEYS.contains(&k.as_str()))
        || (target.color.enabled() && target.color.effects && command.contains_key("effect")));
    let _ikea_guard = if light.as_ref().is_some_and(|target| target.ikea_unfreeze) {
        use std::hash::{Hash, Hasher};
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        key.hash(&mut hash);
        Some(IKEA_COMMANDS[hash.finish() as usize % IKEA_COMMANDS.len()].lock().await)
    } else { None };
    let (parts, ikea, rest, rest_first) = match &light {
        Some(t) => {
            let memory = LIGHT_MEMORY.lock().unwrap().get(&key).cloned().unwrap_or_default();
            let plan = z2m_light::plan(&command, t, &memory);
            LIGHT_MEMORY.lock().unwrap().insert(key.clone(), plan.memory);
            let mut rest = plan.rest;
            if (rest.contains_key("gradient") || rest.contains_key("gradient_style"))
                && let Some(transition) = command.get("transition")
            {
                rest.insert("transition".into(), transition.clone());
            }
            (plan.parts, plan.ikea, rest, plan.rest_first)
        }
        None => (Vec::new(), Vec::new(), command, false),
    };

    let mut last_error = None;
    let mut done_any = false;
    let run_rest = async |done_any: &mut bool, last_error: &mut Option<anyhow::Error>| {
        for (key, value) in translate_rest(rest.clone(), target.map(|device| &device.device)) {
            let result = match (value, &target, &group) {
                (Err(e), _, _) => Err(e),
                (Ok(value), Some(d), _) => hub.set(&d.device.ieee, &key, value).await.map(drop),
                (Ok(value), None, Some(g)) => hub.set_group(g.id, &key, &value),
                (Ok(_), None, None) => Ok(()),
            };
            match result {
                Ok(()) => {
                    *done_any = true;
                    if let (Some(device), Some((timer, duration))) = (target, relay_countdowns.get(&key))
                        && let Err(error) = hub.set(&device.device.ieee, timer.as_str(), duration.clone()).await
                    {
                        warn!("MQTT {name}/set {timer}: {error:#}");
                        *last_error = Some(error);
                    }
                }
                Err(e) => {
                    warn!("MQTT {name}/set {key}: {e:#}");
                    *last_error = Some(e);
                }
            }
        }
    };
    if rest_first {
        run_rest(&mut done_any, &mut last_error).await;
    }
    // Zigbee2MQTT runs every converter, logging the ones that fail
    let mut state_sent = !parts.is_empty();
    for (part, ikea) in parts.into_iter().zip(ikea) {
        let result = async {
            let part = part?;
            if let Some(transition) = ikea {
                let frozen = LIGHT_MEMORY.lock().unwrap().get(&key).and_then(|memory| memory.ikea_frozen_until);
                if transition.needs_stop(frozen, std::time::Instant::now()) {
                    run_light(hub, &target, &group, &members, z2m_light::ikea_stop(), Some(&|| {
                        LIGHT_MEMORY.lock().unwrap().entry(key.clone()).or_default().ikea_frozen_until = None;
                    })).await?;
                }
                run_light(hub, &target, &group, &members, part, Some(&|| {
                    LIGHT_MEMORY.lock().unwrap().entry(key.clone()).or_default().ikea_frozen_until =
                        transition.after_success(std::time::Instant::now());
                })).await
            } else {
                run_light(hub, &target, &group, &members, part, None).await
            }
        }.await;
        match result {
            Ok(()) => done_any = true,
            Err(e) => {
                state_sent = false;
                warn!("MQTT {name}/set: {e:#}");
                last_error = Some(e);
            }
        }
    }
    if !rest_first {
        run_rest(&mut done_any, &mut last_error).await;
    }
    if let Some((device, value)) = countdown
        && state_sent
    {
        match hub.set(&device.device.ieee, "countdown", value).await {
            Ok(_) => done_any = true,
            Err(e) => last_error = Some(e),
        }
    }
    if let Some((view, extras)) = philips_extras && !extras.is_empty() {
        let result = async {
            let native = crate::devices::philips::atomic_light(&extras, &view.device, (None, None))?;
            for frame in native.frames {
                hub.send_philips_command(&view.device.ieee, frame).await?;
            }
            hub.set_state_quiet(&view.device.ieee, native.state);
            if native.refresh {
                refresh_philips_state(hub, &view.device.ieee);
            }
            Ok::<(),anyhow::Error>(())
        }.await;
        match result { Ok(()) => done_any = true, Err(error) => last_error = Some(error) }
    }
    if let Some((view, frame, effect, speed)) = philips_effect {
        match hub.send_philips_command(&view.device.ieee, frame).await {
            Ok(()) => {
                done_any = true;
                let mut state = vec![("effect", json!(effect))];
                if let Some(speed) = speed {
                    state.push(("effect_speed", json!(speed)));
                }
                hub.set_state_quiet(&view.device.ieee, state);
                refresh_philips_state(hub, &view.device.ieee);
            }
            Err(error) => last_error = Some(error),
        }
    }
    // Zigbee2MQTT publishes the state after a command, changed or not: a client that lost
    // track (it thought a light off that was on) is corrected by its next command
    if done_any {
        members.iter().for_each(|m| hub.republish(&m.device.ieee));
    }
    match last_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

fn refresh_philips_state(hub: &Arc<Hub>, ieee: &str) {
    let hub = hub.clone();
    let ieee = ieee.to_owned();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_secs(1)).await;
        let _ = hub.read_philips_state(&ieee).await;
    });
}

fn member_color_temperature_command(step: &z2m_light::Step, via_color: bool) -> anyhow::Result<Option<(u8, Vec<u8>)>> {
    let z2m_light::Step::Command { cluster: crate::zcl::cluster::COLOR, command: 0x0a, payload } = step else {
        return Ok(None);
    };
    if !via_color { return Ok(Some((0x0a, payload.clone()))); }
    crate::devices::ikea::convert_temperature_command(payload).map(|payload| Some((0x07,payload)))
}

async fn run_mixed_color_temperature(
    hub: &Arc<Hub>, group: &Group, members: &[&DeviceView], part: &z2m_light::Part,
    step: &z2m_light::Step, confirmed: Option<&(dyn Fn() + Sync)>,
) -> anyhow::Result<()> {
    let mut failure = None;
    let mut attempted = false;
    let mut confirmed_ikea = false;
    for member in &group.members {
        let Some(view) = members.iter().find(|view| view.device.ieee == member.ieee
            && view.features.iter().any(|feature| feature.key == "color_temp"
                && feature.endpoint.is_none_or(|endpoint| endpoint == member.ep))) else { continue };
        if !view.device.endpoints.iter().any(|endpoint| endpoint.id == member.ep
            && endpoint.in_clusters.contains(&crate::zcl::cluster::COLOR)) { continue; }
        attempted = true;
        let result = async {
            let via_color = crate::devices::catalog::ikea_via_color(&view.device);
            let (command, payload) = member_color_temperature_command(step, via_color)?
                .context("invalid mixed group command")?;
            hub.send_group_member_color(member, command, payload).await
        }.await;
        match result {
            Ok(()) => {
                if crate::devices::catalog::ikea_unfreeze(&view.device) { confirmed_ikea = true; }
                hub.set_state_quiet(&member.ieee, part.state.clone());
                hub.republish(&member.ieee);
            }
            Err(error) => failure = Some(error.context(format!("{} endpoint {}", view.device.name, member.ep))),
        }
    }
    anyhow::ensure!(attempted, "group has no eligible color-temperature endpoints");
    if confirmed_ikea && let Some(confirmed) = confirmed { confirmed(); }
    failure.map_or(Ok(()), Err)
}

#[cfg(feature = "matter")]
pub(crate) async fn send_matter_group_temperature(
    hub: &Arc<Hub>, id: u16, payload: Vec<u8>, state: Vec<(&'static str, Json)>,
) -> anyhow::Result<()> {
    let group = hub.groups().into_iter().find(|group| group.id == id).context("group not found")?;
    let devices = hub.devices();
    let members: Vec<_> = devices.iter().filter(|view| group.members.iter().any(|member| member.ieee == view.device.ieee)).collect();
    if !members.iter().any(|view| crate::devices::catalog::ikea_via_color(&view.device)) {
        return hub.send_group_zcl(id, crate::zcl::cluster::COLOR, 0x0a, &payload, state);
    }
    let part = z2m_light::Part {
        steps: vec![z2m_light::Step::Command { cluster:crate::zcl::cluster::COLOR, command:0x0a, payload }],
        state,
    };
    run_mixed_color_temperature(hub, &group, &members, &part, &part.steps[0], None).await
}

/// Sends one light converter's commands and takes its state
async fn run_light(hub: &Arc<Hub>, target: &Option<&DeviceView>, group: &Option<Group>, members: &[&DeviceView], part: z2m_light::Part, confirmed: Option<&(dyn Fn() + Sync)>) -> anyhow::Result<()> {
    if target.is_none() && let Some(group) = group
        && let [step @ z2m_light::Step::Command { cluster: crate::zcl::cluster::COLOR, command: 0x0a, .. }] = part.steps.as_slice()
        && members.iter().any(|view| crate::devices::catalog::ikea_via_color(&view.device))
        && members.iter().any(|view| !crate::devices::catalog::ikea_via_color(&view.device))
    {
        return run_mixed_color_temperature(hub, group, members, &part, step, confirmed).await;
    }
    let last_command = part.steps.iter().rposition(|step| matches!(step, z2m_light::Step::Command { .. }));
    for (index, step) in part.steps.iter().enumerate() {
        match step {
            z2m_light::Step::Command { cluster, command, payload } => match (target, group) {
                (Some(d), _) => hub.send_zcl_command(&d.device.ieee, *cluster, *command, payload.clone()).await?,
                (None, Some(g)) if confirmed.is_some() => hub.send_ikea_group_command(g.id, *cluster, *command, payload).await?,
                (None, Some(g)) => hub.send_group_zcl(g.id, *cluster, *command, payload, Vec::new())?,
                (None, None) => {}
            },
            z2m_light::Step::Read { cluster, attributes, after_ms } => {
                tokio::time::sleep(Duration::from_millis(*after_ms)).await;
                // A group is read through its first member that has the cluster
                let reader = members.iter().find(|m| m.device.endpoint_with(*cluster).is_some());
                if let Some(m) = reader {
                    hub.read_attrs(&m.device.ieee, *cluster, attributes).await?;
                }
            }
        }
        if last_command == Some(index) && let Some(confirmed) = confirmed {
            confirmed();
        }
    }
    for m in members {
        let values: Vec<(&'static str, Json)> = part.state.iter().filter(|(k, _)| m.features.iter().any(|f| f.key == *k) ||
            (*k == "color" && crate::light_color::Capabilities::from_features(&m.features).enabled())).cloned().collect();
        if !values.is_empty() {
            hub.set_state_quiet(&m.device.ieee, values);
        }
    }
    Ok(())
}

fn mqtt_startup_temperature(feature: &Feature, device: &Device, value: &Json) -> anyhow::Result<Json> {
    let (min, max) = feature.range(device);
    let value = if value == "previous" {
        Some(65_535.0)
    } else if let Some(name) = value.as_str() {
        crate::devices::common::color_temp_preset(name, min, max).or_else(|| name.trim().parse().ok())
    } else {
        value.as_f64()
    }
    .filter(|value| value.is_finite())
    .context("color_temp_startup: expected a number or preset")?;
    if value == 65_535.0 && feature.presets.native().iter().any(|preset| preset.name == "previous" && preset.raw == 65_535) {
        return Ok(json!("previous"));
    }
    let value = match (min, max) {
        (Some(min), _) if value < min => min,
        (_, Some(max)) if value > max => max,
        _ => value,
    };
    anyhow::ensure!((0.0..=65_535.0).contains(&value), "color_temp_startup: value is outside the Zigbee attribute range");
    Ok(json!(value as u16))
}

/// Zigbee2MQTT's names and words for the hub's other features
pub(crate) fn translate_rest(mut command: Map<String, Json>, device: Option<&Device>) -> Vec<(String, anyhow::Result<Json>)> {
    let mut level_config = Vec::new();
    if command.contains_key("level_config") && device.is_some_and(|d|
        crate::devices::catalog::ikea_restore_on_announce(d) || crate::devices::philips::has_light_profile(d))
        && let Some(fields) = command.remove("level_config")
    {
        let fields = match fields {
            Json::String(json) => serde_json::from_str(&json).ok(),
            value => Some(value),
        };
        if let Some(fields) = fields.and_then(|value| value.as_object().cloned()) {
            for key in IKEA_LEVEL_CONFIG_KEYS.iter().copied() {
                if let Some(value) = fields.get(key).filter(|value| !value.is_null()) {
                    level_config.push((key.to_owned(), Ok(value.clone())));
                }
            }
        } else {
            level_config.push(("level_config".into(), Err(anyhow::anyhow!("level_config must be an object"))));
        }
    }
    if let Some(device) = device
        && (command.contains_key("gradient") || command.contains_key("gradient_style"))
        && crate::devices::feature_snapshot(device).iter().any(|feature| feature.key == "gradient")
    {
        let style = command.remove("gradient_style").filter(|value| !value.is_null());
        let colors = command.remove("gradient").filter(|value| !value.is_null())
            .or_else(|| device.state.get("gradient").cloned());
        if let Some(colors) = colors.filter(|colors| !colors.as_array().is_some_and(Vec::is_empty)) {
            let mut gradient = Map::from_iter([("colors".into(), colors)]);
            if let Some(style) = style { gradient.insert("style".into(), style); }
            if let Some(duration) = command.remove("transition").or_else(|| device.options.get("transition").cloned())
                && !duration.is_null() && duration.as_str() != Some("")
            {
                gradient.insert("transition".into(), duration);
            }
            command.insert("gradient".into(), Json::Object(gradient));
        }
    }
    if let Some(device) = device
        && command.keys().any(|key| key.starts_with("on_time_") || key.starts_with("off_wait_time_"))
    {
        for feature in crate::devices::feature_snapshot(device).iter() {
            if feature.endpoint.is_none() || !matches!(feature.source, Source::Attr { write: crate::devices::Write::OnOff, .. }) {
                continue;
            }
            let Some(channel) = feature.key.strip_prefix("state_") else { continue; };
            if !command.contains_key(feature.key.as_str()) { continue; }
            let options: Vec<_> = ["on_time","off_wait_time"].into_iter()
                .filter_map(|key| command.remove(&format!("{key}_{channel}")).map(|value| (key.to_owned(), value)))
                .collect();
            if !options.is_empty() {
                let state = command.get_mut(feature.key.as_str()).expect("relay state is present");
                let value = std::mem::take(state);
                *state = Json::Object(Map::from_iter(options.into_iter().chain([("state".into(), value)])));
            }
        }
    }
    // Zigbee2MQTT's weekly_schedule_<day> keys become one schedule write, so the days that
    // share a schedule go out in one command (as Zigbee2MQTT batches them). The hub checks
    // the device's own limits; here only the text form is read.
    let (days, command): (Map<String, Json>, Map<String, Json>) =
        command.into_iter().partition(|(k, _)| k.strip_prefix("weekly_schedule_").is_some_and(|d| crate::thermostat::DAYS.contains(&d)));
    let schedule = (!days.is_empty()).then(|| {
        let lenient = crate::thermostat::Limits { min: f64::MIN, max: f64::MAX, step: 0.5, max_transitions: usize::MAX };
        let week: anyhow::Result<Map<String, Json>> = days
            .into_iter()
            .map(|(key, value)| {
                let day = &key["weekly_schedule_".len()..];
                let text = value.as_str().with_context(|| format!("{key}: expected text"))?;
                let slots = crate::thermostat::day_from_z2m(text, lenient).with_context(|| format!("Invalid schedule for {day}"))?;
                Ok((day.to_owned(), slots))
            })
            .collect();
        ("weekly_schedule".to_owned(), week.map(Json::Object))
    });
    command
        .into_iter()
        .map(|(key, mut value)| {
            if key == "color_temp_startup"
                && let Some(device) = device
                && let Some(feature) = crate::devices::feature_snapshot(device).iter().find(|feature|
                    feature.key.as_str() == key && matches!(feature.source, Source::Attr {
                        cluster: crate::zcl::cluster::COLOR, attr: 0x4010, write: crate::devices::Write::Attribute, ..
                    }))
            {
                return (key, mqtt_startup_temperature(feature, device, &value));
            }
            if key == "color_options" && device.is_some_and(|device|
                crate::devices::feature_snapshot(device).iter().any(|feature| feature.key == "color_options"))
            {
                let setting = value.as_object().context("color_options must be an object").and_then(|fields| {
                    match fields.get("execute_if_off") {
                        None | Some(Json::Null) => Ok(json!(0)),
                        Some(Json::Bool(enabled)) => Ok(json!(u8::from(*enabled))),
                        _ => anyhow::bail!("execute_if_off must be boolean"),
                    }
                });
                return (key,setting);
            }
            if key == "state"
                && let Some(device) = device
                && let Some(feature) = tuya_state_feature(&crate::devices::feature_snapshot(device))
            {
                let value = match value.as_str() {
                    Some(word) if word.eq_ignore_ascii_case("ON") => json!(true),
                    Some(word) if word.eq_ignore_ascii_case("OFF") => json!(false),
                    _ => value,
                };
                return (feature.key.to_string(), Ok(value));
            }
            let key = match key.as_str() {
                "local_temperature_calibration" if device.is_some_and(|d| d.model.as_deref() == Some("TRVZB")) => "temperature_calibration".to_owned(),
                "local_temperature" if device.is_some_and(|d| d.model.as_deref() == Some("TRVZB")) => "temperature".to_owned(),
                "running_state" if device.is_some_and(|d| d.model.as_deref() == Some("TRVZB")) => "heating".to_owned(),
                "current_heating_setpoint" | "occupied_heating_setpoint" => "setpoint".to_owned(),
                _ => key,
            };
            if let Some((on, off)) = binary_words(&key, device)
                && let Some(word) = value.as_str()
            {
                value = match word {
                    w if w.eq_ignore_ascii_case(on) => json!(true),
                    w if w.eq_ignore_ascii_case(off) => json!(false),
                    _ => value,
                };
            }
            (key, Ok(value))
        })
        .chain(schedule)
        .chain(level_config)
        .collect()
}

pub(crate) enum GetRequest {
    StateOnly,
    Attributes(u16, std::borrow::Cow<'static, [u16]>),
    OptionalAttributes(u16, &'static [u16], Option<u8>),
    PhilipsState,
    Feature(String),
}

pub(crate) fn get_request(key: &str, target: Option<(&crate::store::Device, &[Feature])>) -> GetRequest {
    use crate::zcl::cluster;

    if let Some((device, features)) = target {
        if device.model.as_deref() == Some("TRVZB") {
            match key {
                "local_temperature" => return GetRequest::Feature("temperature".into()),
                "local_temperature_calibration" => return GetRequest::Feature("temperature_calibration".into()),
                "running_state" => return GetRequest::Feature("heating".into()),
                _ => {}
            }
        }
        if key == "state" && let Some(feature) = tuya_state_feature(features) {
            return GetRequest::Feature(feature.key.to_string());
        }
        if matches!(key, "color_temp" | "color_temp_percent" | "color") && crate::devices::catalog::ikea_via_color(device) {
            return GetRequest::Attributes(cluster::COLOR, (&[8, 3, 4][..]).into());
        }
        if matches!(key, "gradient" | "gradient_style") && features.iter().any(|feature| feature.key == "gradient") {
            return GetRequest::Feature("philips_raw".into());
        }
        if key == "level_config" && crate::devices::philips::has_effect(features) {
            let attributes: Vec<u16> = features.iter().filter(|f| IKEA_LEVEL_CONFIG_KEYS.contains(&f.key.as_str()))
                .filter_map(|f| match f.source {
                    Source::Attr { cluster: cluster::LEVEL, attr, .. } => Some(attr),
                    _ => None,
                }).collect();
            if !attributes.is_empty() {
                return GetRequest::Attributes(cluster::LEVEL, attributes.into());
            }
        }
        if key == "level_config" && crate::devices::catalog::ikea_restore_on_announce(device) {
            return GetRequest::OptionalAttributes(cluster::LEVEL, &[0x0010, 0x0012, 0x0013, 0x4000, 0x0011, 0x000f], None);
        }
        if matches!(key, "battery" | "voltage")
            && let Some(feature) = features.iter().find(|feature| feature.key == key &&
                matches!(feature.source, Source::Attr {cluster:cluster::POWER_CONFIG, attr: 0x0020 | 0x0021, write, ..}
                    if write != crate::devices::Write::ReportOnly))
            && let Some(endpoint) = feature.attribute_endpoint(device, cluster::POWER_CONFIG)
        {
            if state_only_battery(device, feature) {
                return GetRequest::StateOnly;
            }
            return GetRequest::OptionalAttributes(cluster::POWER_CONFIG, &[0x0021, 0x0020], Some(endpoint));
        }
        if matches!(key, "state" | "brightness" | "color" | "color_temp" | "color_temp_percent")
            && device.endpoint_with(crate::devices::philips::HUE_EFFECT_CLUSTER).is_some()
            && crate::devices::philips::has_effect(features)
        {
            return GetRequest::PhilipsState;
        }
        if matches!(key, "color" | "color_mode" | "color_temp" | "color_temp_percent") {
            let cap = crate::light_color::Capabilities::from_features(features);
            let has_temperature = features.iter().any(|feature| feature.key == "color_temp");
            if cap.enabled() && (matches!(key, "color" | "color_mode") || has_temperature) {
                let mut attrs = vec![8];
                if key != "color_mode" {
                    // The combined upstream converter reads XY even for lights that
                    // prefer HS, and appends temperature after the color attributes.
                    attrs.extend([3, 4]);
                    if cap.hs { attrs.extend([if cap.enhanced_hue { 0x4000 } else { 0 }, 1]); }
                    if has_temperature { attrs.push(7); }
                }
                return GetRequest::Attributes(cluster::COLOR, attrs.into());
            }
        }
    }
    if !target.is_some_and(|(device, _)| crate::devices::catalog::mqtt_on_off(device, key))
        && let Some((cluster, attrs)) = z2m_light::get_reads(key)
    {
        return GetRequest::Attributes(cluster, attrs.into());
    }
    GetRequest::Feature(translate_rest(Map::from_iter([(key.to_owned(), Json::Null)]), None).remove(0).0)
}

/// `<name>/get`: reads what the keys stand for, then publishes the state
async fn get(hub: &Arc<Hub>, name: &str, keys: Vec<String>) -> anyhow::Result<()> {
    let devices = hub.devices();
    let (target, group) = ControlTarget::Topic(name).resolve(hub, &devices)?;
    let reader = match (&target, &group) {
        (Some(d), _) => d.device.ieee.clone(),
        (None, Some(g)) => g.members.first().context("the group has no members")?.ieee.clone(),
        (None, None) => anyhow::bail!("no device or group named {name}"),
    };
    let mut last_error = None;
    for key in keys {
        let result = match get_request(&key, target.map(|view| (&view.device, view.features.as_ref()))) {
            GetRequest::StateOnly => Err(anyhow::anyhow!("{key} is reported by the device and cannot be requested")),
            GetRequest::Attributes(cluster, attrs) => hub.read_attrs(&reader, cluster, &attrs).await,
            GetRequest::OptionalAttributes(cluster, attrs, endpoint) => {
                for &attr in attrs {
                    if let Err(error) = hub.read_attrs_at(&reader, endpoint, cluster, &[attr]).await {
                        debug!(%reader, cluster, attr, %error, "Optional Zigbee attribute read failed");
                    }
                }
                Ok(())
            }
            GetRequest::PhilipsState => hub.read_philips_state(&reader).await,
            GetRequest::Feature(feature) => hub.read_feature(&reader, &feature).await,
        };
        if let Err(e) = result {
            last_error = Some(e);
        }
    }
    hub.republish(&reader);
    match last_error {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices;

    #[test]
    fn battery_get_preserves_the_reference_sequence_and_optional_voltage() {
        use crate::devices::common::{BATTERY, VOLTAGE};
        let mut device = Device::new("00:17:88:01:0b:1d:bc:29".into(), 1);
        device.endpoints.push(crate::store::Endpoint {
            id: 1, profile: 260, device_id: 0, in_clusters: vec![1], out_clusters: vec![],
        });
        for model in ["TRVZB", "RDM001", "RDM004", "9290030171", "SNZB-02D", "SNZB-02P"] {
            device.model = Some(model.into());
            for fields in [&[BATTERY][..], &[BATTERY, VOLTAGE][..]] {
                let request = get_request("battery", Some((&device, fields)));
                if model.starts_with("SNZB") {
                    assert!(matches!(request, GetRequest::OptionalAttributes(1, [33, 32], Some(1))), "{model}");
                } else {
                    assert!(matches!(request, GetRequest::StateOnly), "{model}");
                }
            }
        }
    }

    #[test]
    fn mixed_group_routes_temperature_using_each_member_protocol() {
        use z2m_light::Step;
        let step = Step::Command { cluster: crate::zcl::cluster::COLOR, command: 0x0a,
            payload: vec![44, 1, 20, 0, 0, 0] };
        assert_eq!(member_color_temperature_command(&step, false).unwrap().unwrap(), (0x0a, vec![44,1,20,0,0,0]));
        let (command, payload) = member_color_temperature_command(&step, true).unwrap().unwrap();
        assert_eq!(command, 0x07);
        assert_eq!(payload.len(), 8);
        assert_eq!(&payload[4..], &[20,0,0,0]);
        let dim = Step::Command { cluster: crate::zcl::cluster::LEVEL, command: 0x04, payload: vec![50,0,0] };
        assert!(member_color_temperature_command(&dim,true).unwrap().is_none());
    }

    fn view(model: &str, state: Json) -> DeviceView {
        view_with_manufacturer(model, None, state)
    }

    fn view_with_manufacturer(model: &str, manufacturer: Option<&str>, state: Json) -> DeviceView {
        let mut device = Device::new("00:17:88:01:0b:1d:bc:29".into(), 0x1234);
        device.name = "Living room".into();
        device.model = Some(model.into());
        device.manufacturer = manufacturer.map(str::to_owned);
        device.state = serde_json::from_value(state).unwrap();
        DeviceView {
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
        }
    }

    fn cfg() -> MqttSettings {
        MqttSettings {
            enabled: true,
            host: "pi".into(),
            ..MqttSettings::default()
        }
    }

    #[test]
    fn relay_memory_commands_and_report_keys_are_distinct() {
        let mut view = view("TS0003", json!({"power_on_behavior":"previous","power_on_behavior_l2":"off"}));
        view.card = Card::Outlet;
        let field = |key, endpoint, write| {
            let mut f = Feature::new(key, key, Kind::Enum {
                values: devices::EnumLabels::Static(&["off", "on", "previous"]),
            }, Place::Config, Source::Attr {
                cluster: 6, attr: 0x8002, ty: 0x30, write, manufacturer: None, report: None,
                conv: devices::Conv::Enum(&[(0, "off"), (1, "on"), (2, "previous")]),
            });
            f.endpoint = Some(endpoint);
            f
        };
        view.features = devices::Shared::Owned(vec![
            field("power_on_behavior", 1, devices::Write::Attribute),
            field("power_on_behavior_l2", 2, devices::Write::ReportOnly),
        ].into());
        let payload = device_payload(&view);
        assert_eq!(payload["power_on_behavior_l1"], "previous");
        assert_eq!(payload["power_on_behavior_l2"], "off");
        assert!(payload.get("power_on_behavior").is_none());
        let discovery = device_discovery(&view, &cfg(), "zigbee2mqtt/relay");
        let select = discovery.iter().find(|(topic, _)| topic.ends_with("/power_on_behavior/config")).unwrap().1;
        assert_eq!(select["value_template"], "{{ value_json.power_on_behavior_l1 }}");
        assert_eq!(select["command_template"], r#"{"power_on_behavior": "{{ value }}"}"#);
        let second = discovery.iter().find(|(topic, _)| topic.ends_with("/power_on_behavior_l2/config")).unwrap().1;
        assert!(second.get("command_topic").is_none());
        view.features = devices::Shared::Owned(vec![field("power_on_behavior", 1, devices::Write::Attribute)].into());
        assert_eq!(device_payload(&view)["power_on_behavior"], "previous");
    }

    #[test]
    fn relay_channels_have_separate_state_exposes_and_discovery_commands() {
        let mut device = view("TS0601", json!({
            "state_l1": true, "state_l2": false, "state_l3": true, "state_l4": false,
            "state_l10": false, "state_l12": true,
        }));
        device.card = Card::Outlet;
        device.features = devices::Shared::Owned(["state_l1", "state_l2", "state_l3", "state_l4", "state_l5", "state_l6",
            "state_l7", "state_l8", "state_l9", "state_l10", "state_l11", "state_l12"]
            .into_iter().enumerate().map(|(i, key)| {
            Feature::new(key, key, Kind::Binary, Place::Card,
                Source::Tuya { dp: i as u8 + 1, dp_type: crate::tuya::dp_type::BOOL, conv: devices::Conv::Bool { on: 1, off: 0 } })
        }).collect());
        let payload = device_payload(&device);
        assert_eq!(payload["state_l1"], "ON");
        assert_eq!(payload["state_l2"], "OFF");
        assert_eq!(payload["state_l3"], "ON");
        assert_eq!(payload["state_l4"], "OFF");
        assert_eq!(payload["state_l10"], "OFF");
        assert_eq!(payload["state_l12"], "ON");
        let exposed = exposes(&device);
        assert_eq!(exposed[1]["type"], "switch");
        assert_eq!(exposed[1]["endpoint"], "l2");
        assert_eq!(exposed[1]["features"][0]["property"], "state_l2");
        assert_eq!(exposed[3]["endpoint"], "l4");
        assert_eq!(exposed[3]["features"][0]["property"], "state_l4");
        assert_eq!(exposed[11]["endpoint"], "l12");
        assert_eq!(exposed[11]["features"][0]["property"], "state_l12");
        let discovery = device_discovery(&device, &cfg(), "zigbee2mqtt/relay");
        assert_eq!(discovery.len(), 12);
        let second = discovery.iter().find(|(topic, _)| topic.ends_with("/state_l2/config")).unwrap().1;
        assert_eq!(second["payload_on"], r#"{"state_l2": true}"#);
        let fourth = discovery.iter().find(|(topic, _)| topic.ends_with("/state_l4/config")).unwrap().1;
        assert_eq!(fourth["payload_on"], r#"{"state_l4": true}"#);
        let last = discovery.iter().find(|(topic, _)| topic.ends_with("/state_l12/config")).unwrap().1;
        assert_eq!(last["payload_on"], r#"{"state_l12": true}"#);
        let fields = translate_rest(Map::from_iter([("state_l2".into(), json!("ON")), ("state_l3".into(), json!("OFF")), ("state_l4".into(), json!("ON"))]), None);
        assert_eq!(fields[0].0, "state_l2");
        assert_eq!(fields[0].1.as_ref().unwrap(), &json!(true));
        assert_eq!(fields[1].0, "state_l3");
        assert_eq!(fields[1].1.as_ref().unwrap(), &json!(false));
        assert_eq!(fields[2].0, "state_l4");
        assert_eq!(fields[2].1.as_ref().unwrap(), &json!(true));
    }

    #[test]
    fn light_state_uses_zigbee2mqtt_names() {
        let v = view("LTA009", json!({"on": true, "level": 138.0, "color_temp": 454.0, "action": "x"}));
        let p = device_payload(&v);
        assert_eq!(p["state"], "ON");
        assert_eq!(p["brightness"], 138.0);
        assert_eq!(p["color_mode"], "color_temp");
        assert!(p.get("action").is_none());
    }

    #[test]
    fn light_discovery_is_one_light_plus_settings() {
        let v = view("LTA009", json!({"color_temp_min": 153, "color_temp_max": 454}));
        let configs = device_discovery(&v, &cfg(), "zigbee2mqtt/Living room");
        let light = &configs["homeassistant/light/zhub_001788010b1dbc29/light/config"];
        assert_eq!(light["schema"], "json");
        assert_eq!(light["command_topic"], "zigbee2mqtt/Living room/set");
        assert_eq!(light["supported_color_modes"], json!(["color_temp"]));
        assert_eq!(light["max_mireds"], 454.0);
        // Covered by the light: no separate brightness entity
        assert!(!configs.keys().any(|k| k.contains("/level/")));
        let power_on = configs.iter().find(|(k, _)| k.contains("/power_on_behavior/")).unwrap().1;
        assert_eq!(power_on["options"], json!(["off", "on", "toggle", "previous"]));
        assert_eq!(power_on["command_template"], r#"{"power_on_behavior": "{{ value }}"}"#);
        assert!(configs.keys().any(|k| k.starts_with("homeassistant/button/") && k.contains("/identify/")));
    }

    #[test]
    fn discovery_omits_unknown_device_metadata_for_all_entities() {
        for model in ["LTA009", "RDM001"] {
            let mut v = view(model, json!({}));
            v.device.model = None;
            let configs = device_discovery(&v, &cfg(), "zigbee2mqtt/Living room");
            assert!(!configs.is_empty());
            for (topic, config) in configs {
                let device = config["device"].as_object().unwrap();
                assert!(!device.contains_key("sw_version"), "{topic}");
                assert!(!device.contains_key("model"), "{topic}");
            }
        }
    }

    #[test]
    fn discovery_preserves_known_device_metadata() {
        let mut v = view("LTA009", json!({}));
        v.device.firmware = Some("1.2.3".into());
        for config in device_discovery(&v, &cfg(), "zigbee2mqtt/Living room").values() {
            assert_eq!(config["device"]["model"], "LTA009");
            assert_eq!(config["device"]["sw_version"], "1.2.3");
        }
    }

    #[test]
    fn weekly_schedule_in_zigbee2mqtt_form() {
        let command = json!({"weekly_schedule_monday": "00:00/18 17:00/22 22:00/19 22:00/19", "weekly_schedule_sunday": "00:00/20", "child_lock": "LOCK"});
        let mut keys = translate_rest(command.as_object().unwrap().clone(), None);
        keys.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(keys[0].0, "child_lock");
        assert_eq!(keys[1].0, "weekly_schedule");
        let week = keys[1].1.as_ref().unwrap();
        assert_eq!(week["monday"].as_array().unwrap().len(), 3);
        assert_eq!(week["sunday"], json!([{"time": "00:00", "temperature": 20.0}]));
        let bad = translate_rest(json!({"weekly_schedule_monday": "00:00/20.3"}).as_object().unwrap().clone(), None);
        assert!(format!("{:#}", bad[0].1.as_ref().unwrap_err()).contains("monday"));

        // The saved schedule goes out as Zigbee2MQTT's text per day
        let mut trv = view("TRVZB", json!({"setpoint": 21.0}));
        trv.device.state.insert("weekly_schedule".into(), week.clone());
        let payload = device_payload(&trv);
        assert_eq!(payload["weekly_schedule_monday"], "00:00/18 17:00/22 22:00/19");
        assert_eq!(payload["weekly_schedule_sunday"], "00:00/20");
        assert!(payload.get("weekly_schedule").is_none());
    }

    #[test]
    fn thermostat_is_a_climate_entity() {
        let mut v = view("TRVZB", json!({"setpoint": 21.0, "system_mode": "heat"}));
        v.device.ieee = "0c:ae:5f:ff:fe:b4:5b:eb".into();
        let configs = device_discovery(&v, &cfg(), "zigbee2mqtt/Valve");
        let climate = configs.iter().find(|(k, _)| k.starts_with("homeassistant/climate/")).unwrap().1;
        assert_eq!(climate["modes"], json!(["off", "auto", "heat"]));
        assert_eq!(climate["min_temp"], 4.0);
        assert_eq!(climate["temp_step"], 0.5);
        assert_eq!(climate["temperature_command_template"], r#"{"setpoint": {{ value }}}"#);
        let lock = configs.iter().find(|(k, _)| k.contains("/child_lock/")).unwrap();
        assert!(lock.0.starts_with("homeassistant/switch/"));
        assert_eq!(lock.1["payload_on"], r#"{"child_lock": true}"#);
        // No entity for the schedule
        assert!(!configs.keys().any(|k| k.contains("weekly_schedule")));
    }

    #[test]
    fn switch_actions_become_device_triggers() {
        let v = view("RDM001", json!({}));
        let configs = device_discovery(&v, &cfg(), "zigbee2mqtt/Wall switch");
        let trigger = configs.iter().find(|(k, _)| k.ends_with("/action_left_press/config")).unwrap().1;
        assert_eq!(trigger["topic"], "zigbee2mqtt/Wall switch/action");
        assert_eq!(trigger["payload"], "left_press");
        assert_eq!(configs.keys().filter(|k| k.contains("device_automation")).count(), 12);
    }

    #[test]
    fn wildcards_leave_topic_names() {
        assert_eq!(topic_name("Lamp #1 + 2/3"), "Lamp _1 _ 2_3");
    }

    #[test]
    fn exposes_use_zigbee2mqtt_names() {
        let props = |e: &[Json]| -> Vec<String> {
            e.iter()
                .flat_map(|x| x.get("features").and_then(Json::as_array).cloned().unwrap_or_else(|| vec![x.clone()]))
                .filter_map(|x| x["property"].as_str().map(str::to_owned))
                .collect()
        };
        let light = exposes(&view("LTA009", json!({"on": true, "level": 100, "color_temp": 300})));
        assert_eq!(light[0]["type"], "light");
        let p = props(&light);
        for key in ["state", "brightness", "color_temp", "power_on_behavior", "linkquality"] {
            assert!(p.iter().any(|k| k == key), "{key} in {p:?}");
        }
        assert!(!p.iter().any(|k| k == "on" || k == "level"));

        let trv = view("TRVZB", json!({"setpoint": 21.5, "heating": true, "temperature": 20.1}));
        let e = exposes(&trv);
        assert_eq!(e[0]["type"], "climate");
        let p = props(&e);
        for key in ["current_heating_setpoint", "system_mode", "running_state", "temperature", "battery"] {
            assert!(p.iter().any(|k| k == key), "{key} in {p:?}");
        }
        assert!(!p.iter().any(|k| k == "setpoint" || k == "weekly_schedule"));
        assert!(p.iter().any(|k| k == "weekly_schedule_monday"));
        let payload = device_payload(&trv);
        assert_eq!(payload["occupied_heating_setpoint"], 21.5);
        assert_eq!(payload["local_temperature"], 20.1);
        assert_eq!(payload["current_heating_setpoint"], 21.5);
        assert_eq!(payload["running_state"], "heat");
    }

    #[test]
    fn child_lock_and_open_window_as_zigbee2mqtt_words() {
        let trv = view("TRVZB", json!({"child_lock": true, "open_window": false}));
        let payload = device_payload(&trv);
        assert_eq!(payload["child_lock"], "LOCK");
        assert_eq!(payload["open_window"], "OFF");
        let e = exposes(&trv);
        let lock = e.iter().find(|x| x["property"] == "child_lock").unwrap();
        assert_eq!((lock["value_on"].clone(), lock["value_off"].clone()), (json!("LOCK"), json!("UNLOCK")));
    }


    #[test]
    fn plug_discovery_is_a_switch_plus_measurements_and_config() {
        let v = view_with_manufacturer("TS011F", Some("_TZ3210_yjm8rn3i"), json!({"on": true, "power": 45.0, "energy": 1.2}));
        let configs = device_discovery(&v, &cfg(), "zigbee2mqtt/Smart Plug");
        let switch = configs.iter().find(|(k, _)| k.contains("/switch/") && k.contains("/on/")).unwrap().1;
        assert_eq!(switch["device_class"], "outlet");
        assert!(!configs.keys().any(|k| k.starts_with("homeassistant/light/")));
        assert_eq!(switch["payload_on"], r#"{"on": true}"#);
        assert_eq!(switch["payload_off"], r#"{"on": false}"#);
        let power = configs.iter().find(|(k, _)| k.contains("/sensor/") && k.contains("/power/")).unwrap().1;
        assert_eq!(power["device_class"], "power");
        assert_eq!(power["unit_of_measurement"], "W");
        let energy = configs.iter().find(|(k, _)| k.contains("/sensor/") && k.contains("/energy/")).unwrap().1;
        assert_eq!(energy["device_class"], "energy");
        assert_eq!(energy["state_class"], "total_increasing");
        assert_eq!(energy["unit_of_measurement"], "kWh");
        let switch_type = configs.iter().find(|(k, _)| k.contains("/select/") && k.contains("/switch_type_button/")).unwrap().1;
        assert_eq!(switch_type["options"], json!(["release", "press"]));
    }

    #[test]
    fn stale_topics_are_only_zhubs_shapes_without_an_owner() {
        let cfg = cfg();
        let names: HashSet<String> = ["Living room".to_owned()].into();
        let configs: HashSet<String> = ["homeassistant/switch/zhub_00178801/on/config".to_owned()].into();
        let retained: Vec<String> = [
            "zigbee2mqtt/Living room",
            "zigbee2mqtt/Living room/availability",
            "zigbee2mqtt/LTA009 80a6",
            "zigbee2mqtt/LTA009 80a6/availability",
            "zigbee2mqtt/bridge/info",
            "zigbee2mqtt/Old/deeper/topic",
            "homeassistant/switch/zhub_00178801/on/config",
            "homeassistant/light/zhub_00178801/light/config",
            "homeassistant/light/zhub_gone/light/config",
            "homeassistant/light/other_tool/light/config",
        ]
        .map(str::to_owned)
        .into();
        assert_eq!(
            stale_topics(&retained, &cfg, &names, &configs),
            [
                "homeassistant/light/zhub_00178801/light/config",
                "homeassistant/light/zhub_gone/light/config",
                "zigbee2mqtt/LTA009 80a6",
                "zigbee2mqtt/LTA009 80a6/availability",
            ]
        );
    }
}
