mod backup;
mod devices;
mod catalog_release;
mod catalog_update;
mod config;
mod firmware;
mod hub;
mod hue_reset;
mod logging;
#[cfg(feature = "matter")]
mod matter;
mod mqtt;
mod ota;
mod networkmap;
mod radio;
mod scenes;
mod sniff;
mod store;
mod thermostat;
mod tuya;
mod web;
mod z2m_light;
mod light_color;
mod zcl;
mod zdo;

use std::io::IsTerminal;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::{CommandFactory, FromArgMatches, Parser, parser::ValueSource};
use tokio::signal::unix::{SignalKind, signal};
use tracing::info;

#[derive(Debug, Parser)]
#[command(version, about = "A lightweight Zigbee hub on top of Ziggurat")]
struct Args {
    /// Optional TOML configuration (default: /opt/etc/zhub.toml when present)
    #[arg(long)]
    config: Option<PathBuf>,

    /// Validate a packed device catalog without opening the radio
    #[arg(long)]
    catalog_validate: Option<PathBuf>,
    /// Measure lookup cost on a synthetic packed catalog without opening the radio
    #[arg(long)]
    catalog_benchmark: Option<PathBuf>,
    /// Serial port of the RCP
    #[arg(long, default_value = "/dev/ttyUSB0")]
    device: String,

    /// Serial baud rate; it must match the RCP firmware build
    #[arg(long, default_value_t = 921_600)]
    baudrate: u32,

    /// Serial flow control must match the RCP build (software for sw_flow, hardware for hw_flow)
    #[arg(long, value_enum, default_value_t = radio::Flow::None)]
    flow_control: radio::Flow,

    /// File holding the network and device records
    #[arg(long, default_value = "/opt/var/lib/zhub/state.json")]
    state: PathBuf,

    /// Address the web UI listens on
    #[arg(long, default_value = "0.0.0.0:8099")]
    listen: String,

    /// Only used when forming a new network
    #[arg(long, default_value_t = 11, value_parser = clap::value_parser!(u8).range(11..=26))]
    channel: u8,

    /// Transmit power (dBm); only used when forming a new network
    #[arg(long, default_value_t = 8)]
    tx_power: i8,

    /// Diagnostics: put the radio in promiscuous mode and log MAC command frames
    #[arg(long)]
    sniff: bool,

    /// Remove the web UI password (for a forgotten one), then run as usual
    #[arg(long)]
    reset_ui_password: bool,

    /// Log level (RUST_LOG takes precedence over startup arguments and TOML)
    #[arg(long, default_value = "info")]
    log_level: String,

    /// Write to a rotating log file instead of stderr
    #[arg(long)]
    log_file: Option<PathBuf>,
}

impl Args {
    fn apply_config(&mut self, config: &config::FileConfig, matches: &clap::ArgMatches) {
        let from_file = |name| matches.value_source(name) != Some(ValueSource::CommandLine);
        if from_file("device") && let Some(device) = &config.device {
            self.device.clone_from(device);
        }
        if from_file("baudrate") && let Some(baudrate) = config.baudrate {
            self.baudrate = baudrate;
        }
        if from_file("flow_control") && let Some(flow_control) = config.flow_control {
            self.flow_control = flow_control;
        }
        if from_file("listen") && let Some(listen) = &config.listen {
            self.listen.clone_from(listen);
        }
        if from_file("state") && let Some(state) = &config.state {
            self.state.clone_from(state);
        }
        if from_file("log_file") && let Some(log_file) = &config.log.file {
            self.log_file = Some(log_file.clone());
        }
    }
}

fn main() -> Result<()> {
    let matches = Args::command().get_matches();
    let mut args = Args::from_arg_matches(&matches).unwrap_or_else(|error| error.exit());
    if let Some(path) = args.catalog_validate.as_deref() {
        println!("{} profiles validated", devices::catalog::validate_packed(path)?);
        return Ok(());
    }
    if let Some(path) = args.catalog_benchmark.as_deref() {
        println!("{}", devices::catalog::benchmark(path)?);
        return Ok(());
    }

    let is_explicit = |name| matches.value_source(name) == Some(ValueSource::CommandLine);
    if std::env::var_os("ZHUB_ENTWARE_DEFAULTS").is_some() {
        if !is_explicit("baudrate") { args.baudrate = 460_800; }
        if !is_explicit("flow_control") { args.flow_control = radio::Flow::Software; }
        if !is_explicit("log_level") { args.log_level = "info,ziggurat_driver=warn".into(); }
        if !is_explicit("log_file") { args.log_file = Some("/opt/var/log/zhub.log".into()); }
    }

    let config_path = match &args.config {
        Some(path) => path.clone(),
        None if is_explicit("state") && !Path::new(config::DEFAULT_PATH).try_exists()? => {
            args.state.with_file_name("zhub.toml")
        }
        None => PathBuf::from(config::DEFAULT_PATH),
    };
    let file = config::FileConfig::load(&config_path, args.config.is_some())?;
    args.apply_config(&file, &matches);
    anyhow::ensure!(args.state != config_path, "the configuration and state paths must be different");

    let rust_log = std::env::var("RUST_LOG").ok();
    let mut startup_overrides: Vec<_> = ["device", "baudrate", "flow_control", "listen", "state", "log_file"]
        .into_iter().filter(|name| is_explicit(name)).collect();
    if is_explicit("log_level") || rust_log.is_some() {
        startup_overrides.push(if rust_log.is_some() { "RUST_LOG" } else { "log_level" });
    }
    let log_override = rust_log.is_some() || is_explicit("log_level");
    let level = if log_override {
        rust_log.as_deref().unwrap_or(&args.log_level)
    } else {
        file.log.level.as_deref().unwrap_or(&args.log_level)
    };
    // The service logs to a file, where color codes are just noise
    let ansi = args.log_file.is_none() && std::io::stderr().is_terminal();
    let logging = logging::Logging::init(level, ansi, args.log_file.as_deref())?;

    // The router has four cores but the work is mostly I/O; two threads save memory
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()?;
    runtime.block_on(run(args, config_path, file, startup_overrides, log_override, logging))
}

async fn run(args: Args, config_path: PathBuf, file: config::FileConfig,
    mut startup_overrides: Vec<&'static str>, log_override: bool, logging: std::sync::Arc<logging::Logging>,
) -> Result<()> {
    let restored = backup::apply_pending(&args.state, Some((&config_path, &file)))
        .context("cannot complete backup restore")?;
    let file = if restored { config::FileConfig::load(&config_path, args.config.is_some())? } else { file };
    let data_dir = args.state.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    match devices::catalog::load_local(data_dir) {
        Ok(Some(count)) => info!("Indexed {count} profiles from the legacy JSON file"),
        Ok(None) => {}
        Err(error) => tracing::warn!("Using bundled device profiles: {error:#}"),
    }
    let mut saved = store::Persisted::load(&args.state)?;
    file.apply_preferences(&mut saved.settings)?;
    if args.state.is_file() && !file.has_preferences()
        && let Err(error) = config::FileConfig::save(&config_path, Some(&saved.settings), None)
    {
        tracing::warn!("Could not migrate saved preferences to TOML: {error:#}");
    }
    if args.reset_ui_password && saved.settings.ui_auth.take().is_some() {
        saved.save(&args.state)?;
    }
    let cli_serial = radio::SerialSettings {
        baudrate: args.baudrate,
        flow_control: args.flow_control,
    };
    let mut serial = saved
        .radio_serial
        .as_ref()
        .filter(|saved| saved.device == args.device && saved.original_cli == cli_serial)
        .map_or(cli_serial, |saved| saved.installed);
    let mut terminate = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    let bind = || async {
        tokio::net::TcpListener::bind(&args.listen)
            .await
            .with_context(|| format!("cannot listen on {}", args.listen))
    };

    let radio = match radio::open(&args.device, serial, args.sniff).await {
        Ok(radio) => radio,
        Err(error) => {
            tracing::warn!("Radio setup required: {error:#}");
            let (setup, receive) = firmware::Setup::new(
                args.device.clone(),
                format!("{error:#}"),
                saved.settings.ui_auth.clone(),
            );
            let listener = bind().await?;
            info!("Dongle firmware setup: http://{}", args.listen);
            let server = axum::serve(listener, web::firmware_router(setup.clone()));
            let (radio, connected_serial, remember_serial) = tokio::select! {
                result = server => return result.map_err(Into::into),
                connected = setup.wait_for_radio(receive, serial, args.sniff) => connected,
                _ = terminate.recv() => return Ok(()),
                _ = interrupt.recv() => return Ok(()),
            };
            serial = connected_serial;
            if remember_serial {
                saved.radio_serial = Some(radio::InstalledFirmwareSerial {
                    device: args.device.clone(),
                    original_cli: cli_serial,
                    installed: serial,
                });
            }
            radio
        }
    };

    if serial != cli_serial {
        // Firmware upload or detection can select different UART settings.
        startup_overrides.push("firmware_serial");
        tracing::info!("Using the adapter's saved firmware serial settings");
    }
    let hub = hub::Hub::start(
        hub::Options {
            device: args.device,
            baudrate: serial.baudrate,
            flow_control: serial.flow_control,
            state_path: args.state,
            channel: args.channel,
            tx_power: args.tx_power,
            sniff: args.sniff,
            ota: file.ota,
            config_path,
            startup_overrides,
            log_override,
            default_log_filter: args.log_level,
            logging,
        },
        saved,
        radio,
    )
    .await?;

    tokio::spawn(mqtt::run(hub.clone()));
    #[cfg(feature = "matter")]
    if let Some(commands) = hub.take_matter_commands() {
        matter::start(hub.clone(), hub.data_dir().join("matter"), commands);
    }

    let listener = bind().await?;
    info!("Web UI: http://{}", args.listen);

    let server = axum::serve(listener, web::router(hub.clone()));
    tokio::spawn(catalog_update::run(hub.clone()));

    tokio::select! {
        result = server => result?,
        _ = terminate.recv() => info!("SIGTERM received, shutting down"),
        _ = interrupt.recv() => info!("SIGINT received, shutting down"),
        // The service script starts zhub again after it exits
        _ = hub.restart_requested() => info!("Restarting"),
    }

    hub.interrupt_ota_on_shutdown();
    hub.stop_stack().await;
    hub.save_now().await?;
    info!("State saved");
    Ok(())
}

#[cfg(test)]
mod config_tests {
    use super::*;

    #[test]
    fn explicit_arguments_override_file_even_when_they_equal_defaults() {
        let matches = Args::command()
            .try_get_matches_from([
                "zhub", "--baudrate", "921600",
                "--log-file", "/opt/var/log/zhub.log",
            ])
            .unwrap();
        let mut args = Args::from_arg_matches(&matches).unwrap();
        args.apply_config(
            &config::FileConfig {
                baudrate: Some(460_800),
                device: Some("/dev/ttyACM0".into()),
                flow_control: Some(radio::Flow::Hardware),
                state: Some("/srv/zhub/state.json".into()),
                log: config::Log { file: Some("/srv/zhub/zhub.log".into()), ..Default::default() },
                ..Default::default()
            },
            &matches,
        );
        assert_eq!(args.baudrate, 921_600);
        assert_eq!(args.device, "/dev/ttyACM0");
        assert_eq!(args.flow_control, radio::Flow::Hardware);
        assert_eq!(args.state, Path::new("/srv/zhub/state.json"));
        assert_eq!(args.log_file.as_deref(), Some(Path::new("/opt/var/log/zhub.log")));
    }
}
