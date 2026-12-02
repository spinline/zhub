use std::io::{ErrorKind, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::store::{MqttSettings, Settings};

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
    #[serde(rename = "settings")]
    pub(crate) preferences: Option<Preferences>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Log {
    pub file: Option<PathBuf>,
    pub level: Option<String>,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Preferences {
    availability_mains_minutes: Option<u32>,
    availability_battery_minutes: Option<u32>,
    permit_join_seconds: Option<u8>,
    matter_enabled: Option<bool>,
    mqtt: Option<MqttSettings>,
}

impl From<&Settings> for Preferences {
    fn from(settings: &Settings) -> Self {
        Self {
            availability_mains_minutes: Some(settings.availability_mains_minutes),
            availability_battery_minutes: Some(settings.availability_battery_minutes),
            permit_join_seconds: Some(settings.permit_join_seconds),
            matter_enabled: Some(settings.matter.enabled),
            mqtt: Some(settings.mqtt.clone()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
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
    pub fn load(filename: &Path, required: bool) -> Result<Self> {
        let content = match std::fs::read_to_string(filename) {
            Ok(content) => content,
            Err(error) if !required && error.kind() == ErrorKind::NotFound => {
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
        config.ota = config.ota.checked()?;
        if let Some(level) = &config.log.level {
            tracing_subscriber::EnvFilter::try_new(level).context("invalid log.level")?;
        }
        Ok(config)
    }

    pub fn has_preferences(&self) -> bool {
        self.preferences.is_some()
    }

    pub fn apply_preferences(&self, settings: &mut Settings) -> Result<()> {
        if let Some(preferences) = &self.preferences {
            let defaults = Settings::default();
            settings.availability_mains_minutes =
                preferences.availability_mains_minutes.unwrap_or(defaults.availability_mains_minutes);
            settings.availability_battery_minutes =
                preferences.availability_battery_minutes.unwrap_or(defaults.availability_battery_minutes);
            settings.permit_join_seconds = preferences.permit_join_seconds.unwrap_or(defaults.permit_join_seconds);
            settings.matter.enabled = preferences.matter_enabled.unwrap_or(defaults.matter.enabled);
            settings.mqtt = preferences.mqtt.clone().unwrap_or(defaults.mqtt);
            settings.log_level.clone_from(&self.log.level);
        } else if self.log.level.is_some() {
            settings.log_level.clone_from(&self.log.level);
        }
        settings.validate()
    }

    pub fn save(path: &Path, settings: Option<&Settings>, ota: Option<Ota>) -> Result<()> {
        use toml_edit::{DocumentMut, Item, Table, value};

        let initial = match std::fs::read_to_string(path) {
            Ok(text) => text,
            Err(error) if error.kind() == ErrorKind::NotFound => String::new(),
            Err(error) => return Err(error).context("cannot read the settings file"),
        };
        let mut document = initial.parse::<DocumentMut>()?;
        if let Some(settings) = settings {
            let preferences = toml_edit::ser::to_document(&Preferences::from(settings))?;
            document["settings"] = Item::Table(preferences.into_table());
            let log = document.entry("log").or_insert_with(|| Item::Table(Table::new()));
            let log = log.as_table_like_mut().context("log must be a TOML table")?;
            if let Some(level) = &settings.log_level {
                log.insert("level", value(level.as_str()));
            } else {
                log.remove("level");
            }
        }
        if let Some(ota) = ota {
            document["ota"] = Item::Table(toml_edit::ser::to_document(&ota.checked()?)?.into_table());
        }
        let updated = document.to_string();
        Self::parse(&updated)?;
        if updated == initial { return Ok(()); }

        let parent = path.parent().filter(|path| !path.as_os_str().is_empty()).unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let suffix = crate::store::hex(&crate::store::random_bytes::<8>());
        let temporary = parent.join(format!(".zhub-config-{suffix}.tmp"));
        let result = (|| -> Result<()> {
            let mut file = std::fs::OpenOptions::new().write(true).create_new(true).mode(0o600).open(&temporary)?;
            file.write_all(updated.as_bytes())?;
            file.sync_all()?;
            std::fs::rename(&temporary, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&temporary);
        } else if let Err(error) = std::fs::File::open(parent).and_then(|dir| dir.sync_all()) {
            tracing::warn!("Cannot sync the configuration directory: {error}");
        }
        result.with_context(|| format!("cannot write settings to {}", path.display()))
    }
}

impl Ota {
    pub fn checked(mut self) -> Result<Self> {
        ensure!(
            (50..=5000).contains(&self.block_delay_ms),
            "ota.block_delay_ms must be between 50 and 5000"
        );
        ensure!(
            (50..=5000).contains(&self.busy_block_delay_ms),
            "ota.busy_block_delay_ms must be between 50 and 5000"
        );
        ensure!(
            (10..=64).contains(&self.max_block_size),
            "ota.max_block_size must be between 10 and 64"
        );
        ensure!(
            (10..=3600).contains(&self.idle_timeout_seconds),
            "ota.idle_timeout_seconds must be between 10 and 3600"
        );
        self.busy_block_delay_ms = self.busy_block_delay_ms.max(self.block_delay_ms);
        Ok(self)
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
    fn preferences_migrate_and_ota_edits_preserve_startup_settings() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("zhub-config-test-{}", crate::store::hex(&crate::store::random_bytes::<8>())));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("zhub.toml");
        std::fs::write(&path, "# custom serial port\ndevice = '/dev/ttyACM0'\n[log]\nfile = '/var/log/zhub.log'\n").unwrap();
        let mut legacy = Settings::default();
        legacy.permit_join_seconds = 99;
        legacy.log_level = Some("warn".into());
        legacy.mqtt.password = Some("private-broker-password".into());
        legacy.matter.enabled = true;
        legacy.matter.passcode = 13579135;
        legacy.ui_auth = Some(crate::store::UiAuth { salt: "salt-fixture".into(), key: "key-fixture".into() });
        let file = FileConfig::load(&path, true).unwrap();
        assert!(!file.has_preferences());
        let expected = legacy.clone();
        file.apply_preferences(&mut legacy).unwrap();
        assert_eq!(legacy, expected);

        FileConfig::save(&path, Some(&legacy), None).unwrap();
        let ota = Ota { max_block_size: 55, ..Default::default() };
        FileConfig::save(&path, None, Some(ota)).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("# custom serial port"));
        assert!(!text.contains("salt-fixture") && !text.contains("13579135"));
        assert_eq!(std::fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        let file = FileConfig::load(&path, true).unwrap();
        assert_eq!(file.device.as_deref(), Some("/dev/ttyACM0"));
        assert_eq!(file.log.file.as_deref(), Some(Path::new("/var/log/zhub.log")));
        assert_eq!(file.ota, ota);

        let mut restored = Settings { matter: legacy.matter.clone(), ui_auth: legacy.ui_auth.clone(), ..Settings::default() };
        file.apply_preferences(&mut restored).unwrap();
        assert_eq!(restored, expected);
        assert!(!restored.public().to_string().contains("private-broker-password"));
        assert!(FileConfig::save(&path, None, Some(Ota { max_block_size: 65, ..ota })).is_err());
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        std::fs::remove_dir_all(&dir).unwrap();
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
