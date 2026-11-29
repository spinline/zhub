//! Standard client-side On/Off commands from remotes and wall switches.
use std::collections::BTreeMap;

use anyhow::{Result, ensure};
use serde::Deserialize;

use super::{EnumLabels, Feature, Kind, Place, Shared, Source};
use crate::{store::Device, zcl::{self, cluster}};

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub(super) enum ButtonCommand {
    On,
    Off,
    Toggle,
}

impl ButtonCommand {
    fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Toggle => "toggle",
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnOffRemote {
    commands: Vec<ButtonCommand>,
    bind: bool,
    #[serde(default)]
    endpoints: BTreeMap<String, u8>,
}

impl OnOffRemote {
    pub(super) fn validate(&self) -> Result<()> {
        ensure!((1..=3).contains(&self.commands.len()), "invalid remote command list");
        ensure!(self.commands.iter().enumerate().all(|(index, command)| !self.commands[..index].contains(command)),
            "duplicate remote command");
        let mut ids = std::collections::BTreeSet::new();
        ensure!(self.endpoints.len() <= 12 && self.endpoints.iter().all(|(name, &endpoint)| {
            !name.is_empty() && name.len() <= 24 && name.bytes().all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
                && (1..=240).contains(&endpoint) && ids.insert(endpoint)
        }), "invalid remote endpoint map");
        Ok(())
    }

    pub(super) fn feature(&self) -> Feature {
        let mut labels = Vec::new();
        for &command in &self.commands {
            if self.endpoints.is_empty() {
                labels.push(Shared::Static(command.name()));
            } else {
                labels.extend(self.endpoints.keys().map(|name| Shared::owned(format!("{}_{name}", command.name()))));
            }
        }
        Feature::new("action", "Action", Kind::Enum { values: EnumLabels::Owned(labels.into()) },
            Place::Card, Source::RemoteOnOff(std::sync::Arc::new(self.clone())))
            .describe("Triggered action, such as a button click")
    }

    pub(crate) fn decode(&self, endpoint: u8, cluster_id: u16, header: &zcl::Header) -> Option<String> {
        if cluster_id != cluster::ON_OFF || header.server_to_client() || header.manufacturer.is_some() {
            return None;
        }
        let command = match header.command {
            0 | 0x40 => ButtonCommand::Off,
            1 => ButtonCommand::On,
            2 => ButtonCommand::Toggle,
            _ => return None,
        };
        // The upstream commands list limits exposed choices, while the wire
        // converter also accepts the other standard On/Off commands.
        Some(match self.endpoints.iter().find(|&(_, id)| *id == endpoint) {
            Some((name, _)) => format!("{}_{name}", command.name()),
            None => command.name().to_owned(),
        })
    }

    pub(crate) fn bindings<'a>(&'a self, device: &'a Device) -> impl Iterator<Item = u8> + 'a {
        device.endpoints.iter().filter_map(|endpoint| {
            (self.bind && endpoint.out_clusters.contains(&cluster::ON_OFF) &&
                (self.endpoints.is_empty() || self.endpoints.values().any(|&id| id == endpoint.id)))
                .then_some(endpoint.id)
        })
    }
}
