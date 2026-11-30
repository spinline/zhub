use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

pub const DEFAULT_PATH: &str = "/opt/etc/zhub.toml";

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct FileConfig {
    pub device: Option<String>,
    pub baudrate: Option<u32>,
    pub flow_control: Option<crate::radio::Flow>,
    pub listen: Option<String>,
    pub state: Option<PathBuf>,
    pub log: Log,
    pub ota: Ota,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub file: Option<PathBuf>,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub struct Ota {
    pub block_delay_ms: u64,
    pub busy_block_delay_ms: u64,
    pub max_block_size: u8,
    pub idle_timeout_seconds: u64,
}

impl Default for Ota {
    fn default() -> Self {
        Self {
            block_delay_ms: 250,
            busy_block_delay_ms: 350,
            max_block_size: 50,
            idle_timeout_seconds: 600,
        }
    }
}

impl FileConfig {
    pub fn load(path: Option<&Path>) -> Result<Self> {
        let filename = path.unwrap_or_else(|| Path::new(DEFAULT_PATH));
        let content = match std::fs::read_to_string(filename) {
            Ok(content) => content,
            Err(error) if path.is_none() && error.kind() == ErrorKind::NotFound => {
                return Ok(Self::default());
            }
            Err(error) => {
                return Err(error).with_context(|| format!("cannot read {}", filename.display()));
            }
        };
        Self::parse(&content)
            .with_context(|| format!("invalid configuration in {}", filename.display()))
    }

    fn parse(content: &str) -> Result<Self> {
        let mut config: Self = toml_edit::de::from_str(content)?;
        ensure!(
            config.baudrate != Some(0),
            "baudrate must be greater than zero"
        );
        ensure!(
            config
                .device
                .as_ref()
                .is_none_or(|device| !device.trim().is_empty()),
            "device cannot be empty"
        );
        ensure!(
            config
                .listen
                .as_ref()
                .is_none_or(|listen| !listen.trim().is_empty()),
            "listen cannot be empty"
        );
        ensure!(
            config
                .state
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "state cannot be empty"
        );
        ensure!(
            config
                .log
                .file
                .as_ref()
                .is_none_or(|path| !path.as_os_str().is_empty()),
            "log.file cannot be empty"
        );
        let ota = &mut config.ota;
        ensure!(
            (50..=5000).contains(&ota.block_delay_ms),
            "ota.block_delay_ms must be between 50 and 5000"
        );
        ensure!(
            (50..=5000).contains(&ota.busy_block_delay_ms),
            "ota.busy_block_delay_ms must be between 50 and 5000"
        );
        ensure!(
            (10..=64).contains(&ota.max_block_size),
            "ota.max_block_size must be between 10 and 64"
        );
        ensure!(
            (10..=3600).contains(&ota.idle_timeout_seconds),
            "ota.idle_timeout_seconds must be between 10 and 3600"
        );
        ota.busy_block_delay_ms = ota.busy_block_delay_ms.max(ota.block_delay_ms);
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn startup_file_paths_are_optional_and_cannot_be_empty() {
        let config = FileConfig::parse(
            "state = '/var/lib/zhub/state.json'\n[log]\nfile = '/var/log/zhub.log'",
        )
        .unwrap();
        assert_eq!(
            config.state.as_deref(),
            Some(Path::new("/var/lib/zhub/state.json"))
        );
        assert_eq!(
            config.log.file.as_deref(),
            Some(Path::new("/var/log/zhub.log"))
        );
        assert!(FileConfig::parse("state = ''").is_err());
        assert!(FileConfig::parse("[log]\nfile = ''").is_err());
    }

    #[test]
    fn partial_configuration_keeps_defaults_and_validates_ota_bounds() {
        let config = FileConfig::parse("baudrate = 460800\n[ota]\nblock_delay_ms = 100").unwrap();
        assert_eq!(config.baudrate, Some(460800));
        assert_eq!(config.ota.block_delay_ms, 100);
        assert_eq!(config.ota.busy_block_delay_ms, 350);
        assert_eq!(config.ota.max_block_size, 50);
        assert_eq!(config.ota.idle_timeout_seconds, 600);
        assert!(FileConfig::parse("[ota]\nblock_delay_ms = 49").is_err());
        assert!(FileConfig::parse("[ota]\nmax_block_size = 65").is_err());
        assert!(FileConfig::parse("[ota]\nidle_timeout_seconds = 0").is_err());
        assert!(FileConfig::parse("[mqtt]\nenabled = true").is_err());
    }
}
