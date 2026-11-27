use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, anyhow};
use serde::{Deserialize, Serialize};
use embedded_io_adapters::tokio_1::FromTokio;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_serial::{FlowControl, SerialPortBuilderExt, SerialStream};
use tracing::{error, info, warn};

use ziggurat_driver::runtime::TokioRuntime;
use ziggurat_driver::ziggurat_ieee_802154::types::Eui64;
use ziggurat_phy::RadioError;
use ziggurat_phy_spinel::SpinelPhy;

/// Serial flow control, as the RCP firmware was built
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Flow {
    None,
    /// XON/XOFF: the RCP pauses the host when its receive buffer fills. Spinel's HDLC
    /// framing escapes both bytes, so the data never contains them.
    Software,
    /// RTS/CTS uses hardware lines to pause either end of the serial link.
    Hardware,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SerialSettings {
    pub baudrate: u32,
    pub flow_control: Flow,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstalledFirmwareSerial {
    pub device: String,
    pub original_cli: SerialSettings,
    pub installed: SerialSettings,
}

pub type RcpPhy = SpinelPhy<TokioRuntime>;

pub struct Radio {
    pub phy: Arc<RcpPhy>,
    pub ieee: Eui64,
}

/// On some dongles opening the port resets the RCP via
/// the DTR/RTS lines. Wait for that boot to finish and drain the leftover bytes, or the
/// Spinel client's first command collides with the reset.
const BOOT_SETTLE: Duration = Duration::from_secs(2);

async fn open_port(device: &str, settings: SerialSettings) -> Result<SerialStream> {
    let mut port = tokio_serial::new(device, settings.baudrate)
        .flow_control(match settings.flow_control {
            Flow::None => FlowControl::None,
            Flow::Software => FlowControl::Software,
            Flow::Hardware => FlowControl::Hardware,
        })
        .open_native_async()
        .with_context(|| format!("cannot open {device}"))?;

    tokio::time::sleep(BOOT_SETTLE).await;
    let mut scratch = [0u8; 256];
    let _ = tokio::time::timeout(Duration::from_millis(200), async {
        loop {
            if port.read(&mut scratch).await? == 0 {
                return Ok::<_, std::io::Error>(());
            }
        }
    })
    .await;

    Ok(port)
}

pub async fn open(device: &str, settings: SerialSettings, sniff: bool) -> Result<Radio> {
    let port = open_port(device, settings).await?;
    let phy = Arc::new(RcpPhy::new());
    let (accept_link, accepted) = oneshot::channel();
    let link = tokio::spawn(maintain_link(phy.clone(), device.to_owned(), settings, sniff, port, accepted));

    match phy.hw_address().await {
        Ok(ieee) => {
            phy.set_close_when_unresponsive(true);
            let _ = accept_link.send(());
            Ok(Radio { phy, ieee })
        }
        Err(error) => {
            link.abort();
            let _ = link.await;
            Err(anyhow!("OpenThread RCP probe failed: {error}"))
        }
    }
}

async fn run_link(phy: &RcpPhy, transport: impl AsyncRead + AsyncWrite + Unpin) -> RadioError {
    let (reader, writer) = tokio::io::split(transport);
    phy.run_link(FromTokio::new(reader), FromTokio::new(writer)).await
}

async fn maintain_link(
    phy: Arc<RcpPhy>,
    device: String,
    settings: SerialSettings,
    sniff: bool,
    mut port: SerialStream,
    accepted: oneshot::Receiver<()>,
) {
    let mut accepted = Some(accepted);
    let mut outage = None;
    let mut delay = Duration::from_secs(1);

    loop {
        let error = if sniff {
            run_link(&phy, crate::sniff::Tap::new(port)).await
        } else {
            run_link(&phy, port).await
        };
        // During firmware detection, a failed probe returns to the setup screen.
        if let Some(accepted) = accepted.take()
            && accepted.await.is_err()
        {
            return;
        }
        if phy.rcp_answered() {
            outage = None;
            delay = Duration::from_secs(1);
        }
        warn!("RCP link failed ({error}), reopening {device}");
        let started = *outage.get_or_insert_with(Instant::now);
        loop {
            if started.elapsed() >= Duration::from_secs(60) {
                // The service supervisor restarts Zhub if the transport stays unavailable.
                error!("RCP link could not be recovered: {device}");
                std::process::exit(1);
            }
            tokio::time::sleep(delay).await;
            delay = (delay * 2).min(Duration::from_secs(8));
            match open_port(&device, settings).await {
                Ok(reopened) => {
                    port = reopened;
                    info!("RCP link reopened: {device}");
                    break;
                }
                Err(error) => warn!("RCP link reopen failed: {error:#}"),
            }
        }
    }
}
