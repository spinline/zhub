//! Offline catalog inspection. This module is only built for the CI harness.
use super::*;
use crate::store::Endpoint;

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

fn inventory(device: &Device, features: &[Feature]) -> Vec<Json> {
    features.iter().filter_map(|feature| {
        if feature.place == devices::Place::Hidden {
            return None;
        }
        let source = match feature.source {
            Source::Attr { cluster, attr, ty, manufacturer, ref conv, write, .. } => json!({
                "kind": "attribute", "cluster": cluster, "attribute": attr, "data_type": ty,
                "manufacturer": manufacturer, "endpoint": feature.attribute_endpoint(device, cluster),
                "on_off_command": matches!(write, Write::OnOff),
                "stateful": matches!(conv, devices::Conv::Meter { .. }),
                "factors": match conv {
                    devices::Conv::Meter { scale, .. } => scale.attributes(),
                    _ => None,
                },
            }),
            Source::Tuya { dp, dp_type, ref conv } => json!({
                "kind": "tuya", "endpoint": tuya_endpoint(device), "dp": dp, "dp_type": dp_type,
                "text": matches!(conv, devices::Conv::Text),
                "binary_on": match conv { devices::Conv::Bool { on, .. } => Some(*on), _ => None },
            }),
            Source::RemoteOnOff(_) => json!({"kind":"remote_on_off"}),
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
    anyhow::ensure!(count == profiles.len(), "JSON inventory does not match packed catalog count");
    let mut rows = Vec::with_capacity(count);
    for profile in profiles {
        let mut device = Device::new("00:12:4b:00:00:00:00:01".into(), 1);
        device.model = profile["model"].as_str().map(str::to_owned);
        device.manufacturer = profile["manufacturer"].as_str().map(str::to_owned);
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
        for extension in profile["extends"].as_array().into_iter().flatten() {
            if extension["type"] == "remote_on_off" {
                let ids: Vec<_> = extension["endpoints"].as_object().into_iter().flatten()
                    .filter_map(|(_, value)| value.as_u64()).filter_map(|id| u8::try_from(id).ok()).collect();
                for id in if ids.is_empty() { vec![1] } else { ids } {
                    endpoint(&mut device, id).out_clusters.push(cluster::ON_OFF);
                }
            }
        }
        device.endpoints.sort_unstable_by_key(|ep| ep.id);

        let factors = interview_factor_reads(&device, &features);
        for (&(ep, cluster, _), attributes) in &factors {
            for &attr in attributes {
                device.metering_factors.insert(devices::meter::factor_key(ep, cluster, attr), 10);
            }
        }
        let (reads, reports) = interview_attributes(&device, &features, &factors);
        let mut configuration = Vec::new();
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
        let feature_sources = inventory(&device, &features);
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
        let no_client_rejected = Hub::ota_route_for_test(&ota_device).is_none();
        let ota_client = endpoint(&mut ota_device, 240);
        ota_client.in_clusters.push(cluster::OTA);
        let server_only_rejected = Hub::ota_route_for_test(&ota_device).is_none();
        endpoint(&mut ota_device, 240).out_clusters.push(cluster::OTA);
        let ota_route = Hub::ota_route_for_test(&ota_device);
        rows.push(json!({
            "ota_route":{"client_endpoint":ota_route,"missing_client_rejected":no_client_rejected,
                "server_only_rejected":server_only_rejected},
            "model":view.device.model,"manufacturer":view.device.manufacturer,"source":view.definition.as_ref().unwrap().source,
            "allows_ota":devices::catalog::allows_ota(&view.device),
            "tuya_query_on_announce":devices::catalog::query_on_announce(&view.device),
            "ikea_via_color":devices::catalog::ikea_via_color(&view.device),
            "endpoints":view.device.endpoints,"exposes":crate::mqtt::exposes(&view),
            "features":feature_sources,"configuration":configuration,
        }));
    }
    serde_json::to_writer(std::fs::File::create(directory.join("inventory-results.json"))?, &rows)?;
    Ok(())
}

#[test]
#[ignore = "run by the cross-stack protocol audit"]
fn protocol_contracts() -> Result<()> {
    let address = [8, 7, 6, 5, 4, 3, 2, 1];
    let values: Vec<_> = [0, 1, 153, 250, 500, 0xfeff, 0xff00, 0xffff]
        .into_iter().map(|raw| json!([raw, crate::light_color::valid_reported_color_temp(raw)])).collect();
    let directory = PathBuf::from(std::env::var("ZHUB_DIFFERENTIAL_DIR")?);
    let sign = Some(crate::devices::philips::SIGNIFY);
    let effect = crate::devices::philips::effect_frames("stop_hue_effect")?.remove(0);
    let hue_commands: Vec<_> = [1, 2, 3, 4, 7].into_iter().map(|command|
        zcl::manufacturer_frame(1, sign, 7, command, &[0x5a, 0x81])).collect();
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
        "color_temperature_reports": values,
    });
    serde_json::to_writer(std::fs::File::create(directory.join("protocol.json"))?, &data)?;
    Ok(())
}
