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
    TuyaScene,
}

impl ButtonCommand {
    fn name(self) -> &'static str {
        match self {
            Self::On => "on",
            Self::Off => "off",
            Self::Toggle => "toggle",
            Self::TuyaScene => "scene",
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
    pub(crate) fn tuya_scene(&self) -> bool {
        self.commands.contains(&ButtonCommand::TuyaScene)
    }

    pub(super) fn validate(&self) -> Result<()> {
        ensure!((1..=3).contains(&self.commands.len()), "invalid remote command list");
        ensure!(self.commands.iter().enumerate().all(|(index, command)| !self.commands[..index].contains(command)),
            "duplicate remote command");
        if self.tuya_scene() {
            ensure!(self.commands.len() == 1 && !self.endpoints.is_empty() &&
                self.endpoints.iter().all(|(name, ep)| name == &ep.to_string()), "invalid Tuya scene mapping");
        }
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

    pub(crate) fn decode(&self, endpoint: u8, cluster_id: u16, header: &zcl::Header, payload: &[u8]) -> Option<String> {
        if cluster_id != cluster::ON_OFF || header.server_to_client() || header.manufacturer.is_some() {
            return None;
        }
        if self.tuya_scene() {
            return (header.cluster_specific() && header.command == 0xfd && !payload.is_empty() &&
                self.endpoints.values().any(|id| *id == endpoint)).then(|| format!("scene_{endpoint}"));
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
            (self.bind && (endpoint.out_clusters.contains(&cluster::ON_OFF) || self.tuya_scene() && endpoint.in_clusters.contains(&cluster::ON_OFF)) &&
                (self.endpoints.is_empty() || self.endpoints.values().any(|&id| id == endpoint.id)))
                .then_some(endpoint.id)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scene_events_require_a_known_button_and_valid_command_header() {
        let remote: OnOffRemote = serde_json::from_str(
            r#"{"commands":["tuya_scene"],"bind":true,"endpoints":{"1":1,"2":2}}"#,
        ).unwrap();
        remote.validate().unwrap();
        let decode = |ep, bytes: &[u8]| {
            let (header, data) = zcl::Header::parse(bytes).unwrap();
            remote.decode(ep, cluster::ON_OFF, &header, data)
        };
        assert_eq!(decode(2, &[1, 0, 0xfd, 0]).as_deref(), Some("scene_2"));
        assert_eq!(decode(3, &[1, 0, 0xfd, 0]), None);
        for frame in [&[1, 0, 0xfd][..], &[9, 0, 0xfd, 0], &[0, 0, 0xfd, 0],
                      &[5, 1, 2, 0, 0xfd, 0], &[1, 0, 2, 0]] {
            assert_eq!(decode(1, frame), None);
        }
        let mut invalid = remote;
        invalid.endpoints.insert("3".into(), 4);
        assert!(invalid.validate().is_err());
    }
}
