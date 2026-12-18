//! Offline catalog inspection. This module is only built for the CI harness.
use super::*;
use crate::store::Endpoint;
use sha2::{Digest, Sha256};

type MeasurementCache = std::collections::BTreeMap<(u16, u16, u8, String), Json>;

fn measurement_contract(feature: &Feature, cluster: u16, attr: u16, ty: u8,
    conv: &devices::Conv, cache: &mut MeasurementCache) -> Option<Json> {
    let range = match (feature.key.as_str(), cluster, attr, ty) {
        ("temperature", 0x0402, 0, 0x29) => -32768..=32767,
        ("humidity", 0x0405, 0, 0x21) => 0..=65535,
        (_, 0xfc11, _, 0x29) if matches!(conv, devices::Conv::Number { .. }) => -32768..=32767,
        (_, 0xfc11, _, 0x21) if matches!(conv, devices::Conv::Number { .. }) => 0..=65535,
        ("temperature", 513, 0, 41) | ("setpoint", 513, 18, 41) => -32768..=32767,
        ("temperature_calibration", 513, 16, 40) => -128..=127,
        ("temporary_mode_duration", 0xfc11, 0x6015, 0x23) => 0..=86400,
        ("voltage", 1, 0x20, 0x20) => 0..=255,
        _ => return None,
    };
    // With no presets, the attribute decoder is determined by the source
    // conversion. Include the raw attribute type and all conversion parameters.
    if !feature.presets.is_empty() {
        return None;
    }
    let signature = (cluster, attr, ty, format!("{conv:?}"));
    if let Some(proof) = cache.get(&signature) {
        return Some(proof.clone());
    }
    let mut digest = Sha256::new();
    for raw in range.clone() {
        match if cluster == 513 { valve_reading(feature, attr, raw) } else { feature.decode_int(raw) } {
            Some(value) => {
                digest.update([1]);
                digest.update(value.as_f64()?.to_le_bytes());
            }
            None => digest.update([0; 9]),
        }
    }
    let proof = json!({"min":range.start(), "max":range.end(), "sha256":crate::store::hex(&digest.finalize())});
    cache.insert(signature, proof.clone());
    Some(proof)
}

fn endpoint(device: &mut Device, id: u8) -> &mut Endpoint {
    if let Some(index) = device.endpoints.iter().position(|ep| ep.id == id) {
        return &mut device.endpoints[index];
    }
    device.endpoints.push(Endpoint {
        id,
        profile: HA_PROFILE,
        device_id: 0,
        in_clusters: Vec::new(),
        out_clusters: Vec::new(),
    });
    device.endpoints.last_mut().unwrap()
}

// Check the production conversion and command builder over every possible
// uint16 input without materializing a fixture for every second.
fn timer_domain(device: &Device, feature: &Feature) -> Option<Json> {
    let ep = feature.attribute_endpoint(device, cluster::ON_OFF)?;
    for seconds in 0..=u16::MAX {
        if feature.decode_int(i64::from(seconds))?.as_f64()? != f64::from(seconds) {
            return None;
        }
        let value = feature.validate(device, json!(seconds));
        if seconds > 43200 {
            if value.is_ok() { return None; }
            continue;
        }
        let (target, frame) = countdown_command(device, feature, &value.ok()?).ok()?;
        let [lo, hi] = seconds.to_le_bytes();
        if target != ep || frame.cluster != cluster::ON_OFF || frame.command != 0x42 ||
            frame.manufacturer.is_some() || frame.payload != [0, lo, hi, lo, hi] {
            return None;
        }
    }
    Some(json!({"endpoint":ep,"identity":65536,"encoded":43201,"rejected":22335}))
}

fn inventory(device: &Device, features: &[Feature], measurement_cache: &mut MeasurementCache) -> Vec<Json> {
    features.iter().filter_map(|feature| {
        if feature.place == devices::Place::Hidden && !matches!(feature.source, Source::Tuya { .. }) {
            return None;
        }
        let source = match feature.source {
            Source::Attr { cluster, attr, ty, manufacturer, ref conv, write, .. } => json!({
                "kind": "attribute", "cluster": cluster, "attribute": attr, "data_type": ty,
                "manufacturer": manufacturer, "endpoint": feature.attribute_endpoint(device, cluster),
                "on_off_command": matches!(write, Write::OnOff),
                "tuya_countdown": matches!(write, Write::TuyaCountdown),
                "timer_domain": if matches!(write, Write::TuyaCountdown) && (device.model.as_deref()==Some("TS0726") || devices::catalog::tuya_switch_channels(device)>0) {
                    timer_domain(device, feature)
                } else { None },
                "units_domain": if feature.key == "temperature_units" && cluster == 0xfc11 && attr == 7 &&
                    ty == 0x21 && manufacturer.is_none() && device.model.as_deref()==Some("SNZB-02D") {
                    let mut valid = Vec::new();
                    for raw in 0..=65535 {
                        if let Some(value) = feature.decode_int(raw) {
                            if valid.len() == 2 { valid.clear(); break; }
                            valid.push(json!([raw,value]));
                        }
                    }
                    Some(valid)
                } else { None },
                "measurement_contract": if manufacturer.is_none() && (matches!(write, Write::ReportOnly)
                    || matches!(device.model.as_deref(), Some("SNZB-02P" | "SNZB-02D" | "TRVZB"))) {
                    measurement_contract(feature, cluster, attr, ty, conv, measurement_cache)
                } else { None },
                "stateful": matches!(conv, devices::Conv::Meter { .. }),
                "factors": match conv {
                    devices::Conv::Meter { scale, .. } => scale.attributes(),
                    _ => None,
                },
            }),
            Source::Tuya { dp, dp_type, ref conv } => json!({
                "kind": "tuya", "endpoint": tuya_endpoint(device), "dp": dp, "dp_type": dp_type,
                "text": matches!(conv, devices::Conv::Text),
                "tuya_single_relay": crate::mqtt::tuya_single_relay(device, feature),
                "binary_on": match conv { devices::Conv::Bool { on, .. } => Some(*on), _ => None },
                "strict_binary_lookup": match conv { devices::Conv::StrictBool { on, off } => Some([*on,*off]), _ => None },
            }),
            Source::Actions(actions) if actions.iter().any(|a| matches!(a, devices::Action::HueButtons(_))) =>
                json!({"kind":"hue_buttons"}),
            Source::RemoteOnOff(ref remote) => json!({"kind":"remote_on_off","tuya_scene":remote.tuya_scene()}),
            Source::Command(command @ (devices::Command::Identify | devices::Command::StandardEffect |
                devices::Command::StandardColorEffect | devices::Command::HueEffect | devices::Command::HueColorEffect)) => {
                let cluster = match command {
                    devices::Command::HueEffect | devices::Command::HueColorEffect => devices::philips::HUE_EFFECT_CLUSTER,
                    _ => cluster::IDENTIFY,
                };
                json!({"kind":"command","endpoint":device.endpoint_with(cluster),
                    "light_effect":matches!(command,devices::Command::StandardColorEffect)})
            }
            _ => json!({"kind": "special"}),
        };
        Some(json!({
            "key": feature.key,
            "kind": feature.kind,
            "access": feature.access,
            "source": source,
        }))
    }).collect()
}

#[test]
#[ignore = "run via the build-time catalog parity harness"]
fn catalog_inventory() -> Result<()> {
    let directory = PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
    let count = devices::catalog::validate_packed(&directory.join(devices::catalog::PACKED_FILE))?;
    devices::catalog::load_local(&directory)?;
    let profiles: Vec<Json> = serde_json::from_reader(std::fs::File::open(directory.join("inventory.json"))?)?;
    let scoped = std::env::var_os("ZHUB_PARITY_SCOPED_INVENTORY").is_some();
    anyhow::ensure!(
        count == profiles.len() || scoped && !profiles.is_empty() && profiles.len() < count,
        "JSON inventory does not match packed catalog scope"
    );
    let mut rows = Vec::with_capacity(profiles.len());
    let mut measurement_cache = MeasurementCache::new();
    for profile in profiles {
        let mut device = Device::new("00:12:4b:00:00:00:00:01".into(), 1);
        device.model = profile["model"].as_str().map(str::to_owned);
        device.manufacturer = profile["manufacturer"].as_str().map(str::to_owned);
        device.firmware = profile["observed"]["firmware"].as_str().map(str::to_owned);
        let definition = devices::definition_info(&device).context("missing selectable catalog profile")?;
        let features = devices::feature_snapshot(&device);
        endpoint(&mut device, 1).in_clusters.push(cluster::BASIC);
        for feature in features.iter() {
            if let Source::Attr { cluster, .. } = feature.source {
                let clusters = &mut endpoint(&mut device, feature.endpoint.unwrap_or(1)).in_clusters;
                if !clusters.contains(&cluster) { clusters.push(cluster); }
            }
            if matches!(feature.source, Source::Command(devices::Command::Identify | devices::Command::StandardEffect |
                devices::Command::StandardColorEffect | devices::Command::HueEffect | devices::Command::HueColorEffect)) {
                let clusters = &mut endpoint(&mut device, feature.endpoint.unwrap_or(1)).in_clusters;
                if !clusters.contains(&cluster::IDENTIFY) {
                    clusters.push(cluster::IDENTIFY);
                }
            }
            if matches!(feature.source, Source::Tuya { .. } | Source::TuyaSchedule { .. }) {
                let ep = devices::catalog::tuya_endpoint(&device).unwrap_or(1);
                let clusters = &mut endpoint(&mut device, ep).in_clusters;
                if !clusters.contains(&tuya::CLUSTER) { clusters.push(tuya::CLUSTER); }
            }
        }
        let legacy = devices::catalog::legacy_tuya(&device);
        // Simulate the full physical relay layout independently of the DP
        // destination, which stays on EP1 even for multi-channel switches.
        if legacy == Some(devices::catalog::LegacyTuya::Relay) {
            for ep in 1..=features.len() as u8 {
                endpoint(&mut device, ep).in_clusters.push(cluster::ON_OFF);
            }
        }
        for extension in profile["extends"].as_array().into_iter().flatten() {
            if extension["type"] == "remote_on_off" {
                let ids: Vec<_> = extension["endpoints"].as_object().into_iter().flatten()
                    .filter_map(|(_, value)| value.as_u64()).filter_map(|id| u8::try_from(id).ok()).collect();
                for id in if ids.is_empty() { vec![1] } else { ids } {
                    endpoint(&mut device, id).out_clusters.push(cluster::ON_OFF);
                }
            }
        }
        if let Some(observed) = profile["observed"].get("endpoints") {
            device.endpoints = serde_json::from_value(observed.clone())?;
        }
        device.endpoints.sort_unstable_by_key(|ep| ep.id);
        if devices::catalog::tuya_state_report_only(&device) {
            assert!(feature_read_plan(&device, "on").is_err());
            device.state.insert("on".into(), json!(false));
            assert!(matches!(feature_read_plan(&device, "on")?, FeatureRead::Cached));
            device.state.remove("on");
        }

        let factors = interview_factor_reads(&device, &features);
        for (&(ep, cluster, _), attributes) in &factors {
            for &attr in attributes {
                device.metering_factors.insert(devices::meter::factor_key(ep, cluster, attr), 10);
            }
        }
        let (mut reads, reports) = interview_attributes(&device, &features, &factors);
        let mut configuration = Vec::new();
        let mut reporting_wire = Vec::new();
        if let Some(endpoint) = device.endpoint_with(cluster::BASIC) {
            for attribute in INTERVIEW_BASIC_ATTRIBUTES {
                configuration.push(json!({"kind":"read","endpoint":endpoint,"cluster":cluster::BASIC,
                    "manufacturer":null,"attribute":attribute}));
            }
        }
        let mut bound = BTreeMap::new();
        for ((endpoint, cluster, manufacturer), ids) in factors {
            for attribute in ids {
                configuration.push(json!({"kind":"factor_read","endpoint":endpoint,"cluster":cluster,
                    "manufacturer":manufacturer,"attribute":attribute}));
            }
        }
        for ((endpoint, cluster, manufacturer), fields) in reports {
            if bound.insert((endpoint, cluster), ()).is_none() {
                configuration.push(json!({"kind":"bind","endpoint":endpoint,"cluster":cluster,"target_endpoint":HUB_ENDPOINT}));
            }
            if devices::philips::has_effect(&features) || matches!(device.model.as_deref(), Some("TRVZB" | "RDM001" | "RDM004" | "9290030171")) {
                let configs: Vec<_> = fields.iter().map(|(_, config)| *config).collect();
                reporting_wire.push(json!({"endpoint":endpoint,"cluster":cluster,
                    "bind":zdo::bind_req([8,7,6,5,4,3,2,1],endpoint,cluster,[24,23,22,21,20,19,18,17],HUB_ENDPOINT),
                    "configure":zcl::manufacturer_frame(0,manufacturer,7,zcl::cmd::CONFIGURE_REPORTING,
                        &zcl::configure_reporting_payload(&configs))}));
            }
            for (_, field) in fields {
                configuration.push(json!({"kind":"report","endpoint":endpoint,"cluster":cluster,
                    "manufacturer":manufacturer,"attribute":field.attribute,"data_type":field.ty,
                    "min":field.min_interval,"max":field.max_interval,
                    "change": if field.ty == types::FLOAT32 {json!(f32::from_bits(field.reportable_change as u32))}
                              else {json!(field.reportable_change)}}));
            }
        }
        for (endpoint, cluster) in extra_binding_targets(&device, &features) {
            if bound.insert((endpoint, cluster), ()).is_none() {
                configuration.push(json!({"kind":"bind","endpoint":endpoint,"cluster":cluster,"target_endpoint":HUB_ENDPOINT}));
            }
        }
        if let Some(ids) = take_tuya_startup_read(&device, &mut reads) {
            for attribute in ids {
                configuration.push(json!({"kind":"read","endpoint":1,"cluster":cluster::ON_OFF,
                    "manufacturer":null,"attribute":attribute}));
            }
        }
        if let Some((endpoint, attributes)) = scene_post_bind_read(&device, &features) {
            for attribute in attributes {
                configuration.push(json!({"kind":"read","endpoint":endpoint,"cluster":cluster::BASIC,
                    "manufacturer":null,"attribute":attribute}));
            }
        }
        if devices::has_ias_zone(&device)
            && let Some(endpoint) = device.endpoint_with(cluster::IAS_ZONE)
        {
            configuration.push(json!({"kind":"ias_enroll","endpoint":endpoint,"cluster":cluster::IAS_ZONE}));
        }
        for ((endpoint, cluster, manufacturer), ids) in reads {
            for attribute in ids {
                configuration.push(json!({"kind":"read","endpoint":endpoint,"cluster":cluster,
                    "manufacturer":manufacturer,"attribute":attribute}));
            }
        }
        for (endpoint, command, body) in tuya_interview_commands(&device) {
            let payload = match command {
                tuya::cmd::MCU_VERSION_REQUEST => json!({"seq":u16::from_le_bytes(body.try_into()?)}),
                _ => json!({}),
            };
            configuration.push(json!({"kind":"command","endpoint":endpoint,"cluster":tuya::CLUSTER,
                "manufacturer":null,"command":command,"payload":payload}));
        }
        let feature_sources = inventory(&device, &features, &mut measurement_cache);
        let view = DeviceView {
            card: devices::card(&device),
            definition: Some(definition),
            features,
            interviewing: false,
            ota_supported: false,
            waiting_for_wake: false,
            pending: Vec::new(),
            pending_reporting_reads: Vec::new(),
            reporting_fields: Vec::new(),
            measurement_poll_interval: None,
            offline: false,
            device,
        };
        let mut ota_device = view.device.clone();
        // Negative controls need a device without any pre-existing OTA client.
        let paired_route = Hub::ota_route_for_test(&ota_device);
        for ep in &mut ota_device.endpoints {
            ep.out_clusters.retain(|&id| id != cluster::OTA);
        }
        let no_client_rejected = Hub::ota_route_for_test(&ota_device).is_none();
        let ota_client = endpoint(&mut ota_device, 240);
        ota_client.in_clusters.push(cluster::OTA);
        let server_only_rejected = Hub::ota_route_for_test(&ota_device).is_none();
        endpoint(&mut ota_device, 240).out_clusters.push(cluster::OTA);
        let ota_route = Hub::ota_route_for_test(&ota_device);
        let battery_get = match crate::mqtt::get_request("battery", Some((&view.device, &view.features))) {
            crate::mqtt::GetRequest::OptionalAttributes(cluster, ids, Some(ep)) if ids.len() == 1 =>
                Some(json!({"endpoint":ep,"cluster":cluster,"wire":zcl::manufacturer_frame(
                    0, None, 7, zcl::cmd::READ_ATTRIBUTES, &zcl::read_attributes_payload(ids))})),
            _ => None,
        };
        let mut firmware_checks = Vec::new();
        if view.device.model.as_deref() == Some("TRVZB") {
            let mut variant = view.device.clone();
            for version in ["1.3.9", "1.4.0", "1.4.9", "?"] {
                variant.firmware = Some(version.into());
                let snapshot = devices::feature_snapshot(&variant);
                firmware_checks.push(json!({"firmware":version,
                    "keys":snapshot.iter().map(|f|f.key.as_str()).collect::<Vec<_>>()}));
            }
        }
        rows.push(json!({
            "battery_get":battery_get, "firmware_checks": firmware_checks,
            "time_checks": if view.device.model.as_deref()==Some("TRVZB") {
                [-18000, 0, 10800].map(|offset| json!({"offset":offset,
                    "wire":time_read_response(&[0, 7], 1_700_000_000, offset, devices::time_base(&view.device))})).to_vec()
            } else { Vec::new() },
            "ota_route":{"observed_endpoint":paired_route,"client_endpoint":ota_route,"missing_client_rejected":no_client_rejected,
                "server_only_rejected":server_only_rejected},
            "model":view.device.model,"firmware":view.device.firmware,"manufacturer":view.device.manufacturer,"source":view.definition.as_ref().unwrap().source,
            "allows_ota":devices::catalog::allows_ota(&view.device),
            "inching_channels":devices::catalog::inching_channels(&view.device),
            "tuya_switch_channels":devices::catalog::tuya_switch_channels(&view.device),
            "tuya_query_on_announce":devices::catalog::query_on_announce(&view.device),
            "legacy_tuya_sensor":legacy == Some(devices::catalog::LegacyTuya::Sensor),
            "legacy_tuya_relay":legacy == Some(devices::catalog::LegacyTuya::Relay),
            "ikea_via_color":devices::catalog::ikea_via_color(&view.device),
            "endpoints":view.device.endpoints,"exposes":crate::mqtt::exposes(&view),
            "features":feature_sources,"configuration":configuration,"reporting_wire":reporting_wire,
        }));
    }
    serde_json::to_writer(std::fs::File::create(directory.join("inventory-results.json"))?, &rows)?;
    Ok(())
}

#[tokio::test]
#[ignore = "run by the cross-stack protocol audit"]
async fn protocol_contracts() -> Result<()> {
    let address = [8, 7, 6, 5, 4, 3, 2, 1];
    let values: Vec<_> = [0, 1, 153, 250, 500, 0xfeff, 0xff00, 0xffff]
        .into_iter().map(|raw| json!([raw, crate::light_color::valid_reported_color_temp(raw)])).collect();
    let directory = PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
    let sign = Some(crate::devices::philips::SIGNIFY);
    let effect = crate::devices::philips::effect_frames("stop_hue_effect")?.remove(0);
    let hue_commands: Vec<_> = [1, 2, 3, 4, 7].into_iter().map(|command|
        zcl::manufacturer_frame(1, sign, 7, command, &[0x5a, 0x81])).collect();
    let mut ias_interview = Vec::new();
    for (scenario, states) in [
        ("already_enrolled", vec![(true, true)]),
        ("initial_enrollment", vec![(false, false), (true, true)]),
        ("wrong_coordinator", vec![(true, false), (true, true)]),
        ("delayed_confirmation", vec![(false, false), (false, true), (true, true)]),
        ("never_confirms", vec![(false, false), (false, true), (false, true), (false, true)]),
    ] {
        let operations = std::cell::RefCell::new(Vec::new());
        let mut states = states.into_iter();
        let confirmed = enroll_ias_zone(
            &address,
            || {
                operations.borrow_mut().push("read");
                let (enrolled, here) = states.next().expect("unexpected IAS read");
                std::future::ready(Ok(vec![
                    zcl::AttributeRecord { id: 0, status: 0, value: Some(Value::Uint(u64::from(enrolled))) },
                    zcl::AttributeRecord { id: 0x0010, status: 0,
                        value: Some(Value::Bytes(if here { address.to_vec() } else { vec![0; 8] })) },
                ]))
            },
            || {
                operations.borrow_mut().push("write");
                std::future::ready(())
            },
            || operations.borrow_mut().push("command"),
        ).await?;
        assert!(states.next().is_none(), "IAS skipped an expected read");
        ias_interview.push(json!({"scenario":scenario,"operations":operations.into_inner(),"confirmed":confirmed}));
    }
    let data = json!({
        "hue_multi": zcl::manufacturer_frame(1, effect.manufacturer, 7, effect.command, &effect.payload),
        "hue_multi_payload": effect.payload,
        "hue_raw_commands": hue_commands,
        "hue_state_read": zcl::manufacturer_frame(0, sign, 7, 0, &zcl::read_attributes_payload(&[2])),
        "hue_state_write": zcl::manufacturer_frame(0, sign, 7, 2, &zcl::write_attribute_payload(2, 0x41, &[2, 0x5a, 0x81])),

        "philips_effect_cluster": crate::devices::philips::HUE_EFFECT_CLUSTER,
        "philips_manufacturer": crate::devices::philips::SIGNIFY,
        "ias_read": zcl::read_attributes_payload(IAS_ENROLLMENT_ATTRIBUTES),
        "ias_write": ias_cie_write(&address),
        "ias_response": ias_enroll_frame(14, 23),
        "ias_interview": ias_interview,
        "color_temperature_reports": values,
    });
    serde_json::to_writer(std::fs::File::create(directory.join("protocol.json"))?, &data)?;
    Ok(())
}
