//! Maps the OTA wire protocol to the hub's requests and device state.
use super::*;
use crate::ota as wire;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

const SYNC_WAIT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_secs(2);

#[derive(Clone, Copy)]
struct Destination {
    nwk: u16,
    profile: u16,
    ep: u8,
}

impl Hub {
    fn ota_endpoint(device: &Device) -> Result<Destination> {
        let ep = device
            .endpoints
            .iter()
            .find(|ep| ep.out_clusters.contains(&cluster::OTA))
            .context("device has no Zigbee OTA client endpoint")?;
        anyhow::ensure!(
            devices::catalog::allows_ota(device),
            "OTA is disabled in this device profile"
        );
        Ok(Destination {
            nwk: device.nwk,
            profile: ep.profile,
            ep: ep.id,
        })
    }

    fn ota_send(&self, dst: Destination, seq: u8, command: u8, body: &[u8]) -> Result<()> {
        self.send(
            dst.nwk,
            dst.profile,
            cluster::OTA,
            HUB_ENDPOINT,
            dst.ep,
            zcl::frame(
                zcl::FC_CLUSTER_SPECIFIC
                    | zcl::FC_SERVER_TO_CLIENT
                    | zcl::FC_DISABLE_DEFAULT_RESPONSE,
                seq,
                command,
                body,
            ),
            true,
        )
    }

    async fn ota_probe(&self, dst: Destination) -> Result<wire::Query> {
        let notice = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            0,
            &[0, 100],
        );
        let result = self
            .request(
                PendingKey::OtaVersion {
                    nwk: dst.nwk,
                    ep: dst.ep,
                },
                dst.nwk,
                dst.profile,
                cluster::OTA,
                HUB_ENDPOINT,
                dst.ep,
                notice,
                Some(SYNC_WAIT),
            )
            .await?;
        wire::Query::parse(&result).context("device returned an invalid OTA query")
    }

    async fn ota_lookup(
        &self,
        ieee: &str,
    ) -> Result<(Device, Destination, wire::Query, Option<wire::Candidate>)> {
        let device = self.device(ieee).context("device not found")?;
        let dst = Self::ota_endpoint(&device)?;
        let query = self.ota_probe(dst).await?;
        let model = device.model.clone();
        let manufacturer = device.manufacturer.clone();
        let candidate = tokio::task::spawn_blocking(move || {
            wire::find(query, model.as_deref(), manufacturer.as_deref())
        })
        .await??;
        Ok((device, dst, query, candidate))
    }

    pub fn ota_status(&self, ieee: &str) -> Result<Json> {
        let device = self.device(ieee).context("device not found")?;
        Ok(device
            .state
            .get("update")
            .cloned()
            .unwrap_or_else(|| json!({"state":"idle","installed_version":device.ota_file_version})))
    }

    pub async fn ota_check(&self, ieee: &str) -> Result<Json> {
        let _guard = self
            .ota_control
            .try_lock()
            .context("another OTA operation is in progress")?;
        anyhow::ensure!(
            self.ota.lock().unwrap().is_none(),
            "an OTA update is active"
        );
        let (_, _, query, candidate) = self.ota_lookup(ieee).await?;
        let update = json!({"state":if candidate.is_some() {"available"} else {"idle"},
            "installed_version":query.current.version,"latest_version":candidate.as_ref().map(|image|image.file_version),
            "update_available":candidate.is_some(),"source":candidate.as_ref().map(|image|image.url.as_str()),
            "release_notes":candidate.as_ref().and_then(|image|image.release_notes.as_deref())});
        self.set_state_values(ieee, vec![("update", update.clone())]);
        Ok(update)
    }

    pub async fn ota_start(self: &Arc<Self>, ieee: &str) -> Result<Json> {
        let guard = self
            .ota_control
            .try_lock()
            .context("another OTA operation is in progress")?;
        anyhow::ensure!(
            self.ota.lock().unwrap().is_none(),
            "an OTA update is active"
        );
        let (device, dst, query, candidate) = self.ota_lookup(ieee).await?;
        let candidate = candidate.context("no compatible newer firmware")?;
        let address = parse_eui64(&device.ieee)?.0;
        let cancel = Arc::new(AtomicBool::new(false));
        let now = Instant::now();
        let active = wire::Active {
            ieee: ieee.to_owned(),
            endpoint: dst.ep,
            query,
            cancel: cancel.clone(),
            started: now,
            last_request: now,
            image: None,
            sent: 0,
            page_id: 0,
            last_publish: now,
            offered: false,
            ended: false,
        };
        let progress = active.progress();
        *self.ota.lock().unwrap() = Some(active);
        self.set_state_values(ieee, vec![("update", progress.clone())]);
        drop(guard);
        let hub = self.clone();
        let ieee = ieee.to_owned();
        let directory = self.data_dir();
        tokio::spawn(async move {
            let flag = cancel.clone();
            let download = tokio::task::spawn_blocking(move || {
                wire::Image::download(&directory, &candidate, query, address, &flag)
            })
            .await;
            let result = match download {
                Ok(Ok(image)) => {
                    let mut ota = hub.ota.lock().unwrap();
                    if let Some(active) = ota
                        .as_mut()
                        .filter(|active| Arc::ptr_eq(&active.cancel, &cancel))
                    {
                        if cancel.load(AtomicOrdering::Relaxed) {
                            Err(anyhow!("OTA cancelled"))
                        } else {
                            active.image = Some(image);
                            active.started = Instant::now();
                            active.last_request = active.started;
                            Ok(active.progress())
                        }
                    } else {
                        return;
                    }
                }
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(status) => {
                    hub.set_state_values(&ieee, vec![("update", status)]);
                    if let Err(error) = hub.ota_send(dst, hub.next_seq(), 0, &[0, 100]) {
                        hub.ota_finish(&ieee, &cancel, "failed", Some(error.to_string()));
                        return;
                    }
                }
                Err(error) => {
                    let state = if cancel.load(AtomicOrdering::Relaxed) {
                        "cancelled"
                    } else {
                        "failed"
                    };
                    hub.ota_finish(&ieee, &cancel, state, Some(error.to_string()));
                    return;
                }
            }
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                let action = {
                    let ota = hub.ota.lock().unwrap();
                    let Some(active) = ota
                        .as_ref()
                        .filter(|active| Arc::ptr_eq(&active.cancel, &cancel))
                    else {
                        return;
                    };
                    if active.ended {
                        return;
                    }
                    if active.expired(Instant::now()) {
                        Some(("failed", Some("device timed out during OTA".into())))
                    } else {
                        None
                    }
                };
                if let Some((state, error)) = action {
                    hub.ota_finish(&ieee, &cancel, state, error);
                    return;
                }
            }
        });
        Ok(progress)
    }

    fn ota_finish(&self, ieee: &str, token: &Arc<AtomicBool>, state: &str, error: Option<String>) {
        let active = {
            let mut slot = self.ota.lock().unwrap();
            if !slot
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(&active.cancel, token))
            {
                return;
            }
            slot.take().unwrap()
        };
        self.set_state_values(ieee,vec![("update",json!({
            "state":state,"installed_version":if state=="idle" {active.image.as_ref().map_or(active.query.current.version,|image|image.identity.version)} else {active.query.current.version},
            "latest_version":active.image.as_ref().map(|image|image.identity.version),"error":error
        }))]);
    }

    pub fn ota_cancel(&self, ieee: &str) -> Result<Json> {
        let (token, downloading) = {
            let ota = self.ota.lock().unwrap();
            let active = ota
                .as_ref()
                .filter(|active| active.ieee == ieee && !active.ended)
                .context("device has no active OTA update")?;
            active.cancel.store(true, AtomicOrdering::Relaxed);
            (active.cancel.clone(), active.image.is_none())
        };
        if !downloading {
            self.ota_finish(ieee, &token, "cancelled", None);
        }
        Ok(json!({"state":if downloading {"cancelling"} else {"cancelled"}}))
    }

    pub fn ota_mqtt_id(&self, id: &str) -> Result<String> {
        let data = self.data.lock().unwrap();
        let id = id.strip_prefix("0x").unwrap_or(id);
        let mut devices = data.devices.values().filter(|device| {
            device.name == id
                || crate::mqtt::topic_name(&device.name) == id
                || device.ieee == id
                || device.ieee.replace(':', "").eq_ignore_ascii_case(id)
        });
        let first = devices.next().context("device not found")?;
        anyhow::ensure!(devices.next().is_none(), "ambiguous device identifier");
        Ok(first.ieee.clone())
    }

    pub(super) fn handle_ota(
        self: &Arc<Self>,
        ieee: &str,
        nwk: u16,
        ep: u8,
        header: &zcl::Header,
        body: &[u8],
    ) {
        let Some(device) = self.device(ieee) else {
            return;
        };
        let Some(endpoint) = device
            .endpoints
            .iter()
            .find(|item| item.id == ep && item.out_clusters.contains(&cluster::OTA))
        else {
            return;
        };
        let dst = Destination {
            nwk,
            profile: endpoint.profile,
            ep,
        };
        let seq = header.seq;
        match header.command {
            0x01 => {
                let Some(query) = wire::Query::parse(body) else {
                    let _ = self.ota_send(dst, seq, 2, &[wire::INVALID_FIELD]);
                    return;
                };
                self.update_device(ieee, |device| {
                    device.ota_file_version = Some(query.current.version)
                });
                self.complete(PendingKey::OtaVersion { nwk, ep }, body.to_vec());
                let mut token_to_complete = None;
                let offer = {
                    let mut ota = self.ota.lock().unwrap();
                    ota.as_mut()
                        .filter(|a| a.ieee == ieee && a.endpoint == ep)
                        .and_then(|active| {
                            let image = active.image.as_ref()?;
                            if active.ended && query.current == image.identity {
                                token_to_complete = Some(active.cancel.clone());
                            }
                            if active.ended
                                || active.cancel.load(AtomicOrdering::Relaxed)
                                || query != active.query
                            {
                                return None;
                            }
                            active.last_request = Instant::now();
                            active.offered = true;
                            Some(image.offer())
                        })
                };
                let _ = self.ota_send(dst, seq, 2, offer.as_deref().unwrap_or(&[wire::NO_IMAGE]));
                if let Some(token) = token_to_complete {
                    self.ota_finish(ieee, &token, "idle", None);
                }
            }
            0x03 | 0x04 => {
                let response = match wire::Block::parse(body, header.command == 0x04) {
                    Some(block)
                        if block.address.is_none_or(|address| {
                            parse_eui64(ieee).is_ok_and(|eui| eui.0 == address)
                        }) =>
                    {
                        block
                    }
                    _ => {
                        let _ = self.ota_send(dst, seq, 5, &[wire::INVALID_FIELD]);
                        return;
                    }
                };
                let job = {
                    let mut ota = self.ota.lock().unwrap();
                    ota.as_mut()
                        .filter(|a| a.ieee == ieee && a.endpoint == ep && a.offered && !a.ended)
                        .and_then(|active| {
                            let image = active.image.as_ref()?;
                            if response.image != image.identity
                                || response.offset > active.sent
                                || response.offset >= image.size
                                || active.cancel.load(AtomicOrdering::Relaxed)
                            {
                                return None;
                            }
                            active.page_id = active.page_id.wrapping_add(1);
                            active.last_request = Instant::now();
                            Some((active.page_id, image.size))
                        })
                };
                let Some((job, size)) = job else {
                    let _ = self.ota_send(dst, seq, 5, &[wire::ABORT]);
                    return;
                };
                if let Some((page, spacing)) = response.page {
                    let hub = self.clone();
                    let ieee = ieee.to_owned();
                    tokio::spawn(async move {
                        let mut offset = response.offset;
                        let end = offset.saturating_add(u32::from(page)).min(size);
                        while offset < end {
                            let Some(next) = hub.ota_block(
                                &ieee,
                                dst,
                                seq,
                                response,
                                job,
                                offset,
                                (end - offset) as usize,
                            ) else {
                                break;
                            };
                            offset = next;
                            if offset < end {
                                tokio::time::sleep(Duration::from_millis(
                                    u64::from(spacing).max(60),
                                ))
                                .await;
                            }
                        }
                    });
                } else {
                    self.ota_block(ieee, dst, seq, response, job, response.offset, 64);
                }
            }
            0x06 if body.len() == 9 => {
                let token = {
                    let ota = self.ota.lock().unwrap();
                    ota.as_ref()
                        .filter(|a| {
                            a.ieee == ieee
                                && a.endpoint == ep
                                && a.offered
                                && !a.cancel.load(AtomicOrdering::Relaxed)
                        })
                        .and_then(|active| {
                            Some((
                                active.cancel.clone(),
                                active.image.as_ref()?.identity,
                                active.sent == active.image.as_ref()?.size,
                            ))
                        })
                };
                if let Some((token, identity, complete)) = token {
                    if wire::Identity::parse(&body[1..]) != Some(identity) {
                        return;
                    }
                    if body[0] != 0 || !complete {
                        self.ota_finish(
                            ieee,
                            &token,
                            "failed",
                            Some(format!(
                                "device ended OTA with status 0x{:02x} before successful transfer",
                                body[0]
                            )),
                        );
                    } else if let Err(error) = self.ota_send(dst, seq, 7, &wire::upgrade(identity))
                    {
                        self.ota_finish(ieee, &token, "failed", Some(error.to_string()));
                    } else {
                        {
                            let mut lock = self.ota.lock().unwrap();
                            if let Some(active) = lock
                                .as_mut()
                                .filter(|active| Arc::ptr_eq(&active.cancel, &token))
                            {
                                active.ended = true;
                            }
                        }
                        self.set_state_values(ieee,vec![("update",json!({"state":"rebooting","progress":100,
                            "installed_version":device.ota_file_version,"latest_version":identity.version}))]);
                        let hub = self.clone();
                        let ieee = ieee.to_owned();
                        tokio::spawn(async move {
                            tokio::time::sleep(Duration::from_secs(20)).await;
                            let report = hub
                                .ota_probe(dst)
                                .await
                                .ok()
                                .filter(|query| query.current == identity);
                            hub.ota_finish(&ieee,&token,if report.is_some() {"idle"} else {"unverified"},
                                report.is_none().then(||"transfer completed, but the new firmware version was not confirmed".into()));
                        });
                    }
                }
            }
            _ => {}
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn ota_block(
        &self,
        ieee: &str,
        dst: Destination,
        seq: u8,
        request: wire::Block,
        job: u64,
        offset: u32,
        max: usize,
    ) -> Option<u32> {
        let (result, token) = {
            let ota = self.ota.lock().unwrap();
            let active = ota.as_ref().filter(|a| {
                a.ieee == ieee
                    && a.page_id == job
                    && !a.ended
                    && !a.cancel.load(AtomicOrdering::Relaxed)
            })?;
            (
                active.image.as_ref()?.block(request, offset, max),
                active.cancel.clone(),
            )
        };
        let (payload, next) = match result {
            Ok(data) => data,
            Err(error) => {
                let _ = self.ota_send(dst, seq, 5, &[wire::ABORT]);
                self.ota_finish(ieee, &token, "failed", Some(error.to_string()));
                return None;
            }
        };
        if token.load(AtomicOrdering::Relaxed) || self.ota_send(dst, seq, 5, &payload).is_err() {
            return None;
        }
        let status = {
            let mut ota = self.ota.lock().unwrap();
            let active = ota
                .as_mut()
                .filter(|a| Arc::ptr_eq(&a.cancel, &token) && a.page_id == job)?;
            active.sent = active.sent.max(next);
            if active.last_publish.elapsed() >= PROGRESS_INTERVAL {
                active.last_publish = Instant::now();
                Some(active.progress())
            } else {
                None
            }
        };
        if let Some(status) = status {
            self.set_state_values(ieee, vec![("update", status)]);
        }
        Some(next)
    }
}
