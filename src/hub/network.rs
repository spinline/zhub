//! Bridge Ziggurat's NVRAM to Zhub's existing state and backup format.

use std::future::pending;
use std::sync::{Arc, Weak};
use std::time::Duration;

use anyhow::{Context, Result, bail};
use tracing::error;
use ziggurat_driver::zigbee_stack::{Nvram, NwkDeviceType, Persisted as Entry, PersistedKey};
use ziggurat_driver::ziggurat_ieee_802154::types::{Nwk, PanId};
use ziggurat_driver::ziggurat_zigbee::constants::WELL_KNOWN_LINK_KEY;

use super::Hub;
use crate::store::{
    Child, LinkKey, NetworkData, Persisted, eui64_to_string, key_to_string, parse_eui64, parse_key,
};

const LEGACY_COUNTER_MARGIN: u32 = 1_000;

/// Old state stores sampled counters. New state stores the end of a reservation
/// before the radio can use it, so the migration margin is needed only once.
pub(super) fn reserve_legacy_margin(network: &mut NetworkData) {
    if !network.counter_reservations {
        network.nwk_frame_counter = network
            .nwk_frame_counter
            .saturating_add(LEGACY_COUNTER_MARGIN);
        network.aps_frame_counter = network
            .aps_frame_counter
            .saturating_add(LEGACY_COUNTER_MARGIN);
        network.counter_reservations = true;
    }
}

pub(super) fn entries(data: &Persisted) -> Result<Vec<Entry>> {
    let network = data
        .network
        .as_ref()
        .context("missing saved coordinator network")?;
    let ieee = parse_eui64(&network.ieee)?;
    let mut entries = vec![
        Entry::DeviceType(NwkDeviceType::Coordinator),
        Entry::Depth(0),
        Entry::PanId(PanId(network.pan_id)),
        Entry::ExtendedPanId(parse_eui64(&network.extended_pan_id)?),
        Entry::NwkAddress(Nwk(0)),
        Entry::IeeeAddress(ieee),
        Entry::NetworkKey {
            key: parse_key(&network.network_key)?,
            seq: network.network_key_seq,
        },
        Entry::TcLinkKey(WELL_KNOWN_LINK_KEY),
        Entry::TrustCenterAddress(ieee),
        Entry::Channel(network.channel),
        Entry::UpdateId(network.update_id),
        Entry::TxPower(network.tx_power),
        Entry::Concentrator(network.concentrator),
        Entry::NetworkManager(Nwk(network.network_manager)),
        Entry::NwkFrameCounter(network.nwk_frame_counter),
        Entry::ApsFrameCounter(network.aps_frame_counter),
    ];
    if let Some(mask) = network.channel_mask {
        entries.push(Entry::ChannelMask(mask));
    }
    for link in &data.link_keys {
        entries.push(Entry::LinkKey {
            ieee: parse_eui64(&link.ieee).context("invalid saved link-key address")?,
            key: parse_key(&link.key).context("invalid saved link key")?,
            rx_counter: link.rx_counter,
        });
    }
    // A child's saved address takes precedence over the last address in the UI.
    // Restore only unambiguous router/device mappings; packets can relearn the rest.
    let mut addresses = std::collections::BTreeMap::new();
    let mut children = std::collections::BTreeSet::new();
    let mut child_addresses = std::collections::BTreeSet::new();
    for child in &data.children {
        let ieee = parse_eui64(&child.ieee).context("invalid saved child address")?;
        children.insert(ieee);
        child_addresses.insert(child.nwk);
        entries.push(Entry::Child {
            ieee,
            nwk: Nwk(child.nwk),
            device_type: if child.router {
                NwkDeviceType::Router
            } else {
                NwkDeviceType::EndDevice
            },
            rx_on_when_idle: child.rx_on_when_idle,
            timeout: child.timeout_seconds.map(Duration::from_secs),
        });
    }
    for device in data.devices.values() {
        if device.nwk == 0 || device.nwk >= 0xfff8 || child_addresses.contains(&device.nwk) {
            continue;
        }
        let Ok(ieee) = parse_eui64(&device.ieee) else {
            continue;
        };
        if !children.contains(&ieee) {
            addresses
                .entry(device.nwk)
                .and_modify(|value| *value = None)
                .or_insert(Some(ieee));
        }
    }
    entries.extend(addresses.into_iter().filter_map(|(nwk, ieee)| {
        Some(Entry::Address {
            ieee: ieee?,
            nwk: Nwk(nwk),
        })
    }));
    Ok(entries)
}

pub(super) struct Store(Weak<Hub>);

impl Store {
    pub(super) fn new(hub: &Arc<Hub>) -> Self {
        Self(Arc::downgrade(hub))
    }
}

fn apply(data: &mut Persisted, entry: Entry) -> Result<()> {
    let network = data
        .network
        .as_mut()
        .context("missing saved coordinator network")?;
    match entry {
        // Never replace a reservation with a smaller counter, including across
        // a normal save that runs concurrently with a critical commit.
        Entry::NwkFrameCounter(counter) => {
            network.nwk_frame_counter = network.nwk_frame_counter.max(counter)
        }
        Entry::ApsFrameCounter(counter) => {
            network.aps_frame_counter = network.aps_frame_counter.max(counter)
        }
        Entry::Channel(channel) => network.channel = channel,
        Entry::UpdateId(id) => network.update_id = id,
        Entry::TxPower(power) => network.tx_power = power,
        Entry::Concentrator(enabled) => network.concentrator = enabled,
        Entry::NetworkManager(manager) => network.network_manager = manager.0,
        Entry::ChannelMask(mask) => network.channel_mask = Some(mask),
        Entry::PanId(id) => network.pan_id = id.0,
        Entry::NetworkKey { key, seq } => {
            network.network_key = key_to_string(&key);
            network.network_key_seq = seq;
        }
        Entry::LinkKey {
            ieee,
            key,
            rx_counter,
        } => {
            let ieee = eui64_to_string(&ieee);
            if let Some(link) = data.link_keys.iter_mut().find(|link| link.ieee == ieee) {
                link.key = key_to_string(&key);
                link.rx_counter = rx_counter;
            } else {
                data.link_keys.push(LinkKey {
                    ieee,
                    key: key_to_string(&key),
                    rx_counter,
                });
            }
        }
        Entry::Child {
            ieee,
            nwk,
            device_type,
            rx_on_when_idle,
            timeout,
        } => {
            let ieee = eui64_to_string(&ieee);
            let child = Child {
                ieee: ieee.clone(),
                nwk: nwk.0,
                rx_on_when_idle,
                router: device_type == NwkDeviceType::Router,
                timeout_seconds: timeout.map(|value| value.as_secs()),
            };
            if let Some(row) = data.children.iter_mut().find(|row| row.ieee == ieee) {
                *row = child;
            } else {
                data.children.push(child);
            }
        }
        other => bail!("unsupported coordinator NVRAM entry {:?}", other.key()),
    }
    Ok(())
}

impl Nvram for Store {
    async fn commit(&mut self, entry: Entry) {
        let Some(hub) = self.0.upgrade() else {
            return pending().await;
        };
        let result = apply(&mut hub.data.lock().unwrap(), entry);
        if let Err(error) = result {
            error!("Cannot persist Zigbee state: {error:#}");
            return pending().await;
        }
        // Nvram::commit has no error return. Keep the reservation or key change
        // blocked until the existing atomic write and fsync both succeed.
        loop {
            match hub.save_now().await {
                Ok(()) => return,
                Err(error) => {
                    error!("Cannot commit Zigbee state, retrying in 5 seconds: {error:#}")
                }
            }
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    }

    async fn write(&mut self, entry: Entry) {
        let Some(hub) = self.0.upgrade() else { return };
        match entry {
            // Route hints are transient. The existing state stores addresses for
            // paired devices, whose announcements update their own records.
            Entry::SourceRoute { .. } | Entry::Route { .. } | Entry::Address { .. } => return,
            _ => {}
        }
        let child_changed = matches!(entry, Entry::Child { .. });
        match apply(&mut hub.data.lock().unwrap(), entry) {
            Ok(()) if child_changed => hub.dirty.notify_one(),
            Ok(()) => {
                // Link-key RX counters can change on every report. Keep the
                // existing five-minute persistence cadence when otherwise idle.
                hub.deferred_network_save
                    .store(true, std::sync::atomic::Ordering::Relaxed);
            }
            Err(error) => error!("Cannot update saved Zigbee state: {error:#}"),
        }
    }

    async fn erase(&mut self, key: PersistedKey) {
        let Some(hub) = self.0.upgrade() else { return };
        let mut data = hub.data.lock().unwrap();
        match key {
            PersistedKey::LinkKey(ieee) => {
                let ieee = eui64_to_string(&ieee);
                data.link_keys.retain(|row| row.ieee != ieee);
            }
            PersistedKey::Child(ieee) => {
                let ieee = eui64_to_string(&ieee);
                data.children.retain(|row| row.ieee != ieee);
            }
            _ => return,
        }
        hub.dirty.notify_one();
    }

    // Zhub owns network creation, backup restore and reset. The stack uses only
    // commit/write/erase when it is started directly as a coordinator.
    async fn load(&mut self) -> Vec<Entry> {
        unreachable!("Zhub restores the coordinator from its state file")
    }

    async fn erase_network(&mut self) {
        unreachable!("Zhub manages the coordinator lifecycle")
    }

    async fn erase_all(&mut self) {
        unreachable!("Zhub manages the coordinator lifecycle")
    }
}
