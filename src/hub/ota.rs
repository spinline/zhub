//! Maps the OTA wire protocol to the hub's requests and device state.
use super::*;
use crate::ota as wire;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

const SYNC_WAIT: Duration = Duration::from_secs(30);
const PROGRESS_INTERVAL: Duration = Duration::from_secs(2);
const VERIFY_RETRY_DELAY: Duration = Duration::from_secs(10);
const VERIFY_REPLY_WAIT: Duration = Duration::from_secs(12);

async fn verify_firmware<F: Future<Output = Option<wire::Query>>>(
    expected: wire::Identity,
    delay: Duration,
    mut probe: impl FnMut() -> F,
) -> bool {
    for attempt in 0..3 {
        if attempt > 0 {
            tokio::time::sleep(delay).await;
        }
        if probe().await.is_some_and(|query| query.current == expected) {
            return true;
        }
    }
    false
}

fn block_delay(
    now: Instant,
    last_block: Option<Instant>,
    foreground: Option<Instant>,
    requested: Duration,
    config: crate::config::Ota,
) -> Duration {
    let Some(last_block) = last_block else {
        return Duration::ZERO;
    };
    let busy = foreground
        .is_some_and(|time| now.saturating_duration_since(time) < Duration::from_millis(500));
    let minimum = Duration::from_millis(if busy {
        config.busy_block_delay_ms
    } else {
        config.block_delay_ms
    });
    requested
        .max(minimum)
        .saturating_sub(now.saturating_duration_since(last_block))
}

#[derive(Clone, Copy)]
pub(super) struct Destination {
    nwk: u16,
    profile: u16,
    ep: u8,
}

// Aborting the page task alone only detaches the driver's SendHandle.
struct BlockSend<'a> {
    hub: &'a Hub,
    handle: ziggurat_driver::zigbee_stack::SendHandle,
}

impl Drop for BlockSend<'_> {
    fn drop(&mut self) {
        if self.handle.status().delivered.is_none() {
            self.hub.stack.cancel_send(self.handle.id());
        }
    }
}

impl Hub {
    #[cfg(test)]
    pub(super) fn ota_route_for_test(device: &Device) -> Option<u8> {
        Self::ota_endpoint(device).ok().map(|target| target.ep)
    }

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

    fn ota_destination(&self, device: &Device) -> Result<Destination> {
        let dst = Self::ota_endpoint(device)?;
        let ieee = parse_eui64(&device.ieee)?;
        let core = self.stack.state.core.lock();
        Self::ota_destination_from_map(dst, ieee, &core.nib.address_map)
    }

    fn ota_destination_from_map(
        mut dst: Destination,
        ieee: Eui64,
        addresses: &ziggurat_driver::zigbee_stack::AddressMap,
    ) -> Result<Destination> {
        if let Some(current) = addresses.nwk_for(ieee) {
            dst.nwk = current.0;
        } else if addresses.claimed_by_other(Nwk(0), Nwk(dst.nwk), ieee) {
            bail!("OTA target no longer owns its previous network address");
        }
        Ok(dst)
    }

    pub(super) fn ota_source(&self, nwk: u16) -> Option<String> {
        // The stack can learn the new short address before the hub handles the announce.
        let mapped = self
            .stack
            .state
            .core
            .lock()
            .nib
            .address_map
            .eui64_for(Nwk(nwk));
        mapped
            .map(|address| eui64_to_string(&address))
            .or_else(|| self.ieee_for_nwk(nwk))
    }

    fn ota_enqueue(
        &self,
        dst: Destination,
        seq: u8,
        command: u8,
        body: &[u8],
    ) -> Result<ziggurat_driver::zigbee_stack::SendHandle> {
        self.stack
            .send_aps_unicast(
                Nwk(dst.nwk),
                dst.profile,
                cluster::OTA,
                HUB_ENDPOINT,
                dst.ep,
                ApsAck::Request,
                None,
                RADIUS,
                zcl::frame(
                    zcl::FC_CLUSTER_SPECIFIC
                        | zcl::FC_SERVER_TO_CLIENT
                        | zcl::FC_DISABLE_DEFAULT_RESPONSE,
                    seq,
                    command,
                    body,
                ),
                None,
                self.is_sleepy(dst.nwk),
                if command == 5 && body.first() == Some(&0) {
                    TxPriority::UserLow
                } else {
                    TxPriority::UserNormal
                },
                RouteDirective::StackDecides,
            )
            .map(|(handle, _)| handle)
            .map_err(|e| anyhow!("cannot queue OTA command {command:#04x}: {e:?}"))
    }

    fn ota_send(&self, dst: Destination, seq: u8, command: u8, body: &[u8]) -> Result<()> {
        self.ota_enqueue(dst, seq, command, body).map(|_| ())
    }

    async fn ota_probe(&self, ieee: &str, dst: Destination, wait: Duration) -> Result<wire::Query> {
        let notice = zcl::frame(
            zcl::FC_CLUSTER_SPECIFIC | zcl::FC_SERVER_TO_CLIENT | zcl::FC_DISABLE_DEFAULT_RESPONSE,
            self.next_seq(),
            0,
            &[0, 100],
        );
        let result = self
            .request(
                PendingKey::OtaVersion {
                    ieee: parse_eui64(ieee)?.0,
                    ep: dst.ep,
                },
                dst.nwk,
                dst.profile,
                cluster::OTA,
                HUB_ENDPOINT,
                dst.ep,
                notice,
                Some(wait),
            )
            .await?;
        wire::Query::parse(&result).context("device returned an invalid OTA query")
    }

    async fn ota_candidate(device: &Device, query: wire::Query) -> Result<Option<wire::Candidate>> {
        let model = device.model.clone();
        let manufacturer = device.manufacturer.clone();
        tokio::task::spawn_blocking(move || {
            wire::find(query, model.as_deref(), manufacturer.as_deref())
        })
        .await?
    }

    pub fn ota_status(&self, ieee: &str) -> Result<Json> {
        let device = self.device(ieee).context("device not found")?;
        Ok(device
            .state
            .get("update")
            .cloned()
            .unwrap_or_else(|| json!({"state":"idle","installed_version":device.ota_file_version})))
    }

    pub async fn ota_check(self: &Arc<Self>, ieee: &str) -> Result<Json> {
        self.ota_request(ieee, false).await
    }

    pub async fn ota_start(self: &Arc<Self>, ieee: &str) -> Result<Json> {
        self.ota_request(ieee, true).await
    }

    async fn ota_request(self: &Arc<Self>, ieee: &str, start: bool) -> Result<Json> {
        let _guard = self
            .ota_control
            .try_lock()
            .context("another OTA operation is in progress")?;
        anyhow::ensure!(
            self.ota.lock().unwrap().is_none(),
            "an OTA update is active"
        );
        anyhow::ensure!(
            self.ota_waiting(ieee).is_none(),
            "device already has a pending OTA request"
        );
        let device = self.device(ieee).context("device not found")?;
        let dst = self.ota_destination(&device)?;
        let query = match self.ota_probe(ieee, dst, SYNC_WAIT).await {
            Ok(query) => query,
            Err(error) if !device.rx_on_when_idle && error.is::<NoReply>() => {
                let update = json!({
                    "state":"waiting_for_device",
                    "operation": if start {"start"} else {"check"},
                    "installed_version":device.ota_file_version,
                });
                self.set_state_values(ieee, vec![("update", update.clone())]);
                self.save_now().await?;
                return Ok(update);
            }
            Err(error) => return Err(error),
        };
        let candidate = Self::ota_candidate(&device, query).await?;
        if start {
            self.ota_begin(
                ieee,
                dst,
                query,
                candidate.context("no compatible newer firmware")?,
            )
        } else {
            Ok(self.ota_checked(ieee, query, candidate))
        }
    }

    fn ota_checked(
        &self,
        ieee: &str,
        query: wire::Query,
        candidate: Option<wire::Candidate>,
    ) -> Json {
        let update = json!({"state":if candidate.is_some() {"available"} else {"idle"},
            "installed_version":query.current.version,"latest_version":candidate.as_ref().map(|image|image.file_version),
            "latest_version_label":candidate.as_ref().and_then(wire::Candidate::version_label),
            "update_available":candidate.is_some(),"source":candidate.as_ref().map(|image|image.url.as_str()),
            "release_notes":candidate.as_ref().and_then(|image|image.release_notes.as_deref())});
        self.set_state_values(ieee, vec![("update", update.clone())]);
        update
    }

    fn ota_waiting(&self, ieee: &str) -> Option<bool> {
        let data = self.data.lock().unwrap();
        let update = data.devices.get(ieee)?.state.get("update")?;
        (update["state"] == "waiting_for_device").then(|| update["operation"] == "start")
    }

    pub(super) fn ota_wake(
        self: &Arc<Self>,
        ieee: &str,
        incoming: Option<(Destination, wire::Query)>,
    ) {
        {
            let mut slot = self.ota.lock().unwrap();
            if let Some(active) = slot.as_mut() {
                if incoming.is_none()
                    && active.ieee == ieee
                    && active.waiting_to_transfer()
                    && active
                        .last_notice
                        .is_none_or(|time| time.elapsed() >= Duration::from_secs(60))
                    && let Some(device) = self.device(ieee).filter(|device| !device.rx_on_when_idle)
                    && let Ok(dst) = self.ota_destination(&device)
                {
                    active.last_notice = Some(Instant::now());
                    if let Err(error) = self.ota_send(dst, self.next_seq(), 0, &[0, 100]) {
                        warn!(ieee, %error, "cannot notify awake OTA client");
                    }
                }
                return;
            }
        }
        let Some(start) = self.ota_waiting(ieee) else {
            return;
        };
        let Ok(guard) = self.ota_control.clone().try_lock_owned() else {
            return;
        };
        if incoming.is_none() {
            let mut last = self.ota_wake_attempts.lock().unwrap();
            if last
                .get(ieee)
                .is_some_and(|time| time.elapsed() < Duration::from_secs(60))
            {
                return;
            }
            last.retain(|_, time| time.elapsed() < Duration::from_secs(60));
            last.insert(ieee.to_owned(), Instant::now());
        }
        let hub = self.clone();
        let ieee = ieee.to_owned();
        tokio::spawn(async move {
            let _guard = guard;
            if hub.ota_waiting(&ieee) != Some(start) || hub.ota.lock().unwrap().is_some() {
                return;
            }
            let Some(device) = hub.device(&ieee) else {
                return;
            };
            if Self::ota_endpoint(&device).is_err() {
                return;
            }
            let (dst, query) = match incoming {
                Some(pair) => pair,
                None => {
                    let Ok(dst) = hub.ota_destination(&device) else {
                        return;
                    };
                    match hub.ota_probe(&ieee, dst, SYNC_WAIT).await {
                        Ok(query) => (dst, query),
                        Err(error) => {
                            debug!(ieee, %error, "scheduled OTA probe will wait for the next wake");
                            return;
                        }
                    }
                }
            };
            let candidate = Self::ota_candidate(&device, query).await;
            // The session lock serializes this transition with cancellation.
            let mut slot = hub.ota.lock().unwrap();
            if hub.ota_waiting(&ieee) != Some(start) {
                return;
            }
            match candidate {
                Ok(Some(candidate)) if start => {
                    if let Err(error) =
                        hub.ota_begin_locked(&ieee, dst, query, candidate, &mut slot)
                    {
                        warn!(ieee, %error, "cannot start scheduled OTA");
                    }
                }
                Ok(candidate) => {
                    hub.ota_checked(&ieee, query, candidate);
                }
                Err(error) => {
                    warn!(ieee, %error, "scheduled OTA lookup failed; request remains pending")
                }
            }
        });
    }

    fn ota_begin(
        self: &Arc<Self>,
        ieee: &str,
        dst: Destination,
        query: wire::Query,
        candidate: wire::Candidate,
    ) -> Result<Json> {
        self.ota_begin_locked(ieee, dst, query, candidate, &mut self.ota.lock().unwrap())
    }

    fn ota_begin_locked(
        self: &Arc<Self>,
        ieee: &str,
        dst: Destination,
        query: wire::Query,
        candidate: wire::Candidate,
        slot: &mut Option<wire::Active>,
    ) -> Result<Json> {
        let address = parse_eui64(ieee)?.0;
        let cancel = Arc::new(AtomicBool::new(false));
        let now = Instant::now();
        let watchdog = Arc::new(Notify::new());
        let active = wire::Active {
            ieee: ieee.to_owned(),
            endpoint: dst.ep,
            query,
            cancel: cancel.clone(),
            started: now,
            last_request: now,
            image: None,
            sent: 0,
            acknowledged: 0,
            page_id: 0,
            block_task: None,
            last_block: None,
            last_notice: None,
            last_publish: now,
            offered: false,
            sleepy: self
                .device(ieee)
                .is_some_and(|device| !device.rx_on_when_idle),
            transfer_started: false,
            watchdog: watchdog.clone(),
            ended: false,
        };
        let progress = active.progress();
        *slot = Some(active);
        self.set_state_values(ieee, vec![("update", progress.clone())]);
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
                            hub.set_state_values(&ieee, vec![("update", active.progress())]);
                            if let Ok(current) = hub
                                .device(&ieee)
                                .context("device not found")
                                .and_then(|device| hub.ota_destination(&device))
                            {
                                active.endpoint = current.ep;
                                active.last_notice = Some(Instant::now());
                                let notification =
                                    hub.ota_send(current, hub.next_seq(), 0, &[0, 100]);
                                if active.sleepy {
                                    if let Err(error) = notification {
                                        warn!(ieee, %error, "OTA notify could not be queued; waiting for device wake");
                                    }
                                    Ok(())
                                } else {
                                    notification
                                }
                            } else {
                                Err(anyhow!("OTA target unavailable"))
                            }
                        }
                    } else {
                        return;
                    }
                }
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.into()),
            };
            match result {
                Ok(()) => {}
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
                let deadline = {
                    let mut slot = hub.ota.lock().unwrap();
                    let Some(active) = slot
                        .as_ref()
                        .filter(|active| Arc::ptr_eq(&active.cancel, &cancel) && !active.ended)
                    else {
                        return;
                    };
                    let deadline =
                        active.deadline(Duration::from_secs(hub.ota_settings().idle_timeout_seconds));
                    if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
                        hub.ota_finish_locked(
                            &ieee,
                            &mut slot,
                            "failed",
                            Some("device timed out during OTA".into()),
                        );
                        return;
                    }
                    deadline
                };
                if let Some(deadline) = deadline {
                    tokio::select! {
                        _ = watchdog.notified() => {},
                        _ = tokio::time::sleep_until(deadline.into()) => {},
                    }
                } else {
                    watchdog.notified().await;
                }
            }
        });
        Ok(progress)
    }

    fn ota_finish(&self, ieee: &str, token: &Arc<AtomicBool>, state: &str, error: Option<String>) {
        let mut slot = self.ota.lock().unwrap();
        if slot
            .as_ref()
            .is_some_and(|active| Arc::ptr_eq(&active.cancel, token))
        {
            self.ota_finish_locked(ieee, &mut slot, state, error);
        }
    }

    fn ota_finish_locked(
        &self,
        ieee: &str,
        slot: &mut Option<wire::Active>,
        state: &str,
        error: Option<String>,
    ) {
        let Some(active) = slot.take() else { return };
        active.watchdog.notify_one();
        if let Some(task) = &active.block_task {
            task.abort();
        }
        let (state, error) = if active.cancel.load(AtomicOrdering::Relaxed) {
            ("cancelled", None)
        } else {
            (state, error)
        };
        if state == "failed" {
            warn!(
                ieee,
                ?error,
                submitted = active.sent,
                last_successful_offset = active.acknowledged,
                idle_seconds = active.last_request.elapsed().as_secs(),
                "OTA session failed"
            );
        }
        let latest_version = active.image.as_ref().map(|image| image.identity.version);
        let installed_version = if state == "idle" {
            latest_version.unwrap_or(active.query.current.version)
        } else {
            active.query.current.version
        };
        self.set_state_values(ieee, vec![("update", json!({
            "state":state, "installed_version":installed_version, "latest_version":latest_version, "error":error
        }))]);
    }

    pub async fn ota_cancel(self: &Arc<Self>, ieee: &str) -> Result<Json> {
        let status = self.ota_cancel_inner(ieee)?;
        self.save_now().await?;
        Ok(status)
    }

    fn ota_cancel_inner(&self, ieee: &str) -> Result<Json> {
        let mut ota = self.ota.lock().unwrap();
        if ota.as_ref().is_none_or(|active| active.ieee != ieee) && self.ota_waiting(ieee).is_some()
        {
            let status = json!({"state":"cancelled"});
            self.set_state_values(ieee, vec![("update", status.clone())]);
            return Ok(status);
        }
        let active = ota
            .as_mut()
            .filter(|active| active.ieee == ieee && !active.ended)
            .context("device has no active OTA update")?;
        active.cancel.store(true, AtomicOrdering::Relaxed);
        if active.image.is_none() {
            let mut status = active.progress();
            status["state"] = json!("cancelling");
            self.set_state_values(ieee, vec![("update", status.clone())]);
            return Ok(status);
        }
        self.ota_finish_locked(ieee, &mut ota, "cancelled", None);
        Ok(json!({"state":"cancelled"}))
    }

    pub fn interrupt_ota_on_shutdown(&self) {
        let mut slot = self.ota.lock().unwrap();
        let Some(active) = slot.take() else { return };
        active.watchdog.notify_one();
        active.cancel.store(true, AtomicOrdering::Relaxed);
        if let Some(task) = active.block_task {
            task.abort();
        }
        self.data.lock().unwrap().recover_interrupted_ota();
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
                let version = query.current.version;
                let mut refresh = false;
                self.update_device(ieee, |device| {
                    refresh = device
                        .ota_file_version
                        .is_some_and(|previous| previous != version);
                    if refresh {
                        device.firmware = None;
                        device.firmware_read_at_ota_version = None;
                    }
                    device.ota_file_version = Some(version);
                });
                if let Ok(address) = parse_eui64(ieee) {
                    self.complete(
                        PendingKey::OtaVersion {
                            ieee: address.0,
                            ep,
                        },
                        body.to_vec(),
                    );
                }
                self.ota_wake(ieee, Some((dst, query)));
                let mut token_to_complete = None;
                let offer = {
                    let mut ota = self.ota.lock().unwrap();
                    ota.as_mut()
                        .filter(|active| active.ieee == ieee)
                        .and_then(|active| {
                            if active.ended
                                && active
                                    .image
                                    .as_ref()
                                    .is_some_and(|image| query.current == image.identity)
                            {
                                token_to_complete = Some(active.cancel.clone());
                            }
                            (active.endpoint == ep)
                                .then(|| active.offer_for(query, Instant::now()))
                                .flatten()
                        })
                };
                let _ = self.ota_send(dst, seq, 2, offer.as_deref().unwrap_or(&[wire::NO_IMAGE]));
                if let Some(token) = token_to_complete {
                    self.ota_finish(ieee, &token, "idle", None);
                }
                if refresh {
                    self.pending_writes
                        .lock()
                        .unwrap()
                        .entry(ieee.to_owned())
                        .or_default()
                        .insert(FIRMWARE_REFRESH.to_owned(), json!(version));
                    self.dirty.notify_one();
                    self.flush_pending_writes(nwk);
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
                        warn!(ieee, seq, "invalid OTA block/page request");
                        let _ = self.ota_send(dst, seq, 5, &[wire::INVALID_FIELD]);
                        return;
                    }
                };
                let mut slot = self.ota.lock().unwrap();
                let Some(active) = slot
                    .as_mut()
                    .filter(|active| active.ieee == ieee && active.endpoint == ep)
                else {
                    debug!(
                        ieee,
                        seq,
                        offset = response.offset,
                        "OTA request has no matching session"
                    );
                    let _ = self.ota_send(dst, seq, 5, &[wire::ABORT]);
                    return;
                };
                let was_waiting = active.waiting_to_transfer();
                let Some(size) = active.accept_block(response, Instant::now()) else {
                    warn!(ieee, seq, offset = response.offset, image = ?response.image, last_successful_offset = active.acknowledged, "OTA block request rejected");
                    let _ = self.ota_send(dst, seq, 5, &[wire::ABORT]);
                    return;
                };
                if was_waiting {
                    self.set_state_values(ieee, vec![("update", active.progress())]);
                }
                if response.offset == active.sent {
                    // A request for the next byte also proves receipt when an ACK was lost.
                    active.acknowledged = active.acknowledged.max(response.offset);
                } else if response.offset < active.sent {
                    debug!(
                        ieee,
                        seq,
                        offset = response.offset,
                        submitted = active.sent,
                        last_successful_offset = active.acknowledged,
                        "OTA block requested again"
                    );
                } else if response.offset > active.sent {
                    info!(
                        ieee,
                        offset = response.offset,
                        "OTA client requested a resume offset"
                    );
                }
                let hub = self.clone();
                let ieee = ieee.to_owned();
                let job = active.page_id;
                let token = active.cancel.clone();
                active.block_task = Some(
                    tokio::spawn(async move {
                        let (page, spacing) = response.page.unwrap_or((64, 0));
                        let mut offset = response.offset;
                        let end = if response.page.is_some() {
                            offset.saturating_add(u32::from(page)).min(size)
                        } else {
                            offset.saturating_add(u32::from(response.max)).min(size)
                        };
                        while offset < end {
                            let Some(next) = hub
                                .ota_block(
                                    &ieee,
                                    dst,
                                    seq,
                                    response,
                                    &token,
                                    job,
                                    offset,
                                    (end - offset) as usize,
                                    Duration::from_millis(u64::from(spacing)),
                                )
                                .await
                            else {
                                break;
                            };
                            offset = next;
                            if response.page.is_none() {
                                break;
                            }
                        }
                    })
                    .abort_handle(),
                );
            }
            0x06 if body.len() == 9 => {
                let Some(identity) = wire::Identity::parse(&body[1..]) else {
                    return;
                };
                let mut slot = self.ota.lock().unwrap();
                let Some(active) = slot
                    .as_mut()
                    .filter(|active| active.ieee == ieee && active.endpoint == ep)
                else {
                    return;
                };
                if active.ended
                    && active
                        .image
                        .as_ref()
                        .is_some_and(|image| image.identity == identity)
                    && body[0] == 0
                {
                    // The device may retry Upgrade End if it missed our response.
                    let _ = self.ota_send(dst, seq, 7, &wire::upgrade(identity));
                    return;
                }
                let Some(complete) = active.received_end(identity, body[0]) else {
                    return;
                };
                let token = active.cancel.clone();
                active.watchdog.notify_one();
                if !complete {
                    self.ota_finish_locked(
                        ieee,
                        &mut slot,
                        "failed",
                        Some(format!(
                            "device ended OTA with status 0x{:02x} before successful transfer",
                            body[0],
                        )),
                    );
                    return;
                }
                if let Some(image) = &active.image
                    && active.sent < image.size
                {
                    info!(
                        ieee,
                        submitted = active.sent,
                        image_size = image.size,
                        "OTA client accepted the image; firmware will be verified after reboot"
                    );
                }
                if let Err(error) = self.ota_send(dst, seq, 7, &wire::upgrade(identity)) {
                    self.ota_finish_locked(ieee, &mut slot, "failed", Some(error.to_string()));
                    return;
                }
                self.set_state_values(ieee, vec![("update", json!({
                    "state":"rebooting", "progress":100, "installed_version":device.ota_file_version, "latest_version":identity.version
                }))]);
                let hub = self.clone();
                let ieee = ieee.to_owned();
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_secs(20)).await;
                    let verified = verify_firmware(identity, VERIFY_RETRY_DELAY, || async {
                        let pending = hub
                            .ota
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|active| Arc::ptr_eq(&active.cancel, &token));
                        if !pending {
                            return None;
                        }
                        let current = hub.ota_destination(&hub.device(&ieee)?).ok()?;
                        hub.ota_probe(&ieee, current, VERIFY_REPLY_WAIT).await.ok()
                    })
                    .await;
                    hub.ota_finish(
                        &ieee,
                        &token,
                        if verified { "idle" } else { "unverified" },
                        (!verified).then(|| {
                            "transfer completed, but the new firmware version was not confirmed"
                                .into()
                        }),
                    );
                });
            }
            _ => {}
        }
    }

    pub(super) async fn refresh_ota_firmware(&self, ieee: &str, version: &Json) -> Result<()> {
        let device = self.device(ieee).context("device not found")?;
        if device.ota_file_version.map(u64::from) != version.as_u64() {
            return Ok(());
        }
        let Some(ep) = device.endpoint_with(cluster::BASIC) else {
            return Ok(());
        };
        let dst = self.ota_destination(&device)?;
        // An unsupported build attribute leaves the verified OTA number as the fallback.
        self.read_attributes(dst.nwk, ep, cluster::BASIC, None, &[0x4000])
            .await?;
        self.update_device(ieee, |device| {
            if device.ota_file_version.map(u64::from) == version.as_u64() {
                device.firmware_read_at_ota_version = device.ota_file_version;
            }
        });
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    async fn ota_block(
        &self,
        ieee: &str,
        dst: Destination,
        seq: u8,
        request: wire::Block,
        token: &Arc<AtomicBool>,
        job: u64,
        offset: u32,
        max: usize,
        spacing: Duration,
    ) -> Option<u32> {
        // A page request can cover multiple blocks. Retry the same offset a
        // bounded number of times before yielding to the client's next request.
        let attempts = if request.page.is_some() { 3 } else { 1 };
        'retry: for attempt in 1..=attempts {
            let (handle, next) = loop {
                let delay = {
                    let mut slot = self.ota.lock().unwrap();
                    let active = slot.as_mut().filter(|active| {
                        Arc::ptr_eq(&active.cancel, token)
                            && active.page_id == job
                            && !active.ended
                            && !active.cancel.load(AtomicOrdering::Relaxed)
                    })?;
                    let foreground = *self.ota_foreground.lock().unwrap();
                    let config = self.ota_settings();
                    let delay = block_delay(
                        Instant::now(),
                        active.last_block,
                        foreground,
                        spacing,
                        config,
                    );
                    if delay.is_zero() {
                        let (payload, next) = match active.image.as_ref()?.block(
                            request,
                            offset,
                            max,
                            config.max_block_size,
                        ) {
                            Ok(data) => data,
                            Err(error) => {
                                let _ = self.ota_send(dst, seq, 5, &[wire::ABORT]);
                                self.ota_finish_locked(
                                    ieee,
                                    &mut slot,
                                    "failed",
                                    Some(error.to_string()),
                                );
                                return None;
                            }
                        };
                        active.last_block = Some(Instant::now());
                        match self.ota_enqueue(dst, seq, 5, &payload) {
                            Ok(handle) => {
                                active.sent = active.sent.max(next);
                                break (BlockSend { hub: self, handle }, next);
                            }
                            Err(error) => {
                                warn!(ieee, seq, offset, attempt, last_successful_offset = active.acknowledged,
                                %error, "OTA block queue rejected send");
                                continue 'retry;
                            }
                        }
                    }
                    delay
                };
                tokio::time::sleep(delay).await;
            };

            // Wait outside the session lock. A newer request may supersede this page.
            let result = handle.handle.delivered().await;
            let handed_off = if result.is_err() {
                handle.handle.status().handed_off
            } else {
                None
            };
            let mut slot = self.ota.lock().unwrap();
            let active = slot.as_mut().filter(|active| {
                Arc::ptr_eq(&active.cancel, token) && active.page_id == job && !active.ended
            })?;
            if let Err(error) = result {
                warn!(
                    ieee,
                    seq,
                    offset,
                    attempt,
                    last_successful_offset = active.acknowledged,
                    ?handed_off,
                    ?error,
                    "OTA block delivery failed"
                );
                continue;
            }
            let now = Instant::now();
            active.acknowledge_block(next, now);
            if now.duration_since(active.last_publish) >= PROGRESS_INTERVAL {
                active.last_publish = now;
                self.set_state_values(ieee, vec![("update", active.progress())]);
            }
            return Some(next);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};

    #[test]
    fn block_spacing_increases_after_other_zigbee_traffic() {
        let now = Instant::now();
        let last = Some(now - Duration::from_millis(50));
        let quiet = Some(now - Duration::from_secs(1));
        assert_eq!(
            block_delay(now, last, quiet, Duration::ZERO, Default::default()),
            Duration::from_millis(200)
        );
        assert_eq!(
            block_delay(now, last, Some(now), Duration::ZERO, Default::default()),
            Duration::from_millis(300)
        );
        assert_eq!(
            block_delay(
                now,
                last,
                Some(now),
                Duration::from_millis(450),
                Default::default()
            ),
            Duration::from_millis(400)
        );
        assert_eq!(
            block_delay(now, None, Some(now), Duration::ZERO, Default::default()),
            Duration::ZERO
        );
        let custom = crate::config::Ota {
            block_delay_ms: 100,
            busy_block_delay_ms: 175,
            ..Default::default()
        };
        assert_eq!(
            block_delay(now, last, quiet, Duration::ZERO, custom),
            Duration::from_millis(50)
        );
        assert_eq!(
            block_delay(now, last, Some(now), Duration::ZERO, custom),
            Duration::from_millis(125)
        );
    }

    #[test]
    fn startup_preserves_interrupted_ota_for_interviewed_devices() {
        let mut saved = Persisted::default();
        let ieee = "00:00:00:00:00:00:00:01";
        let mut device = Device::new(ieee.into(), 1);
        device.interviewed = true;
        device
            .state
            .insert("update".into(), json!({"state":"updating","progress":20}));
        saved.devices.insert(ieee.into(), device);
        apply_default_names(&mut saved);
        assert!(saved.recover_interrupted_ota());
        assert_eq!(saved.devices[ieee].state["update"]["state"], "interrupted");
    }

    #[tokio::test]
    async fn verification_retries_with_the_latest_address_and_checks_version() {
        let identity = wire::Identity {
            manufacturer: 1,
            image_type: 2,
            version: 3,
        };
        let mut device = Device::new("00:00:00:00:00:00:00:01".into(), 0x1234);
        device.endpoints.push(store::Endpoint {
            id: 1,
            profile: HA_PROFILE,
            out_clusters: vec![cluster::OTA],
            ..Default::default()
        });
        let ieee = parse_eui64(&device.ieee).unwrap();
        let mut address_map = ziggurat_driver::zigbee_stack::AddressMap::new(Nwk(0), Eui64([0; 8]));
        address_map.restore_mapping(Nwk(0), ieee, Nwk(0x1234));
        let addresses = RefCell::new(Vec::new());
        let verified = verify_firmware(identity, Duration::ZERO, || {
            let dst = Hub::ota_destination_from_map(
                Hub::ota_endpoint(&device).unwrap(),
                ieee,
                &address_map,
            )
            .unwrap();
            addresses.borrow_mut().push(dst.nwk);
            // The Zigbee stack learns the new address before a device announce reaches the hub.
            address_map.restore_mapping(Nwk(0), ieee, Nwk(0x5678));
            let current = if dst.nwk == 0x1234 {
                wire::Identity {
                    version: 2,
                    ..identity
                }
            } else {
                identity
            };
            std::future::ready(Some(wire::Query {
                current,
                hardware: None,
            }))
        })
        .await;
        assert!(verified);
        assert_eq!(*addresses.borrow(), [0x1234, 0x5678]);
        assert_eq!(device.nwk, 0x1234);
        address_map.forget_address(Nwk(0x5678));
        address_map.restore_mapping(Nwk(0), Eui64([2; 8]), Nwk(0x1234));
        assert!(
            Hub::ota_destination_from_map(Hub::ota_endpoint(&device).unwrap(), ieee, &address_map)
                .is_err()
        );

        let attempts = Cell::new(0);
        let verified = verify_firmware(identity, Duration::ZERO, || {
            attempts.set(attempts.get() + 1);
            std::future::ready(None)
        })
        .await;
        assert!(!verified);
        assert_eq!(attempts.get(), 3);
    }
}
