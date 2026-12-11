# Configuration

### Startup configuration

Zhub loads `/opt/etc/zhub.toml` by default. Use `--config /path/to/zhub.toml`
to select a different file. If you supply `--state` and the default TOML
file is absent, Zhub uses `zhub.toml` beside the state file. Explicit startup
arguments override matching TOML values. For the log filter, `RUST_LOG` has
the highest priority. The included Entware service supplies defaults that
TOML can override. An older service script with explicit flags still takes
precedence for those fields.

```toml
# device = "/dev/ttyUSB0"
# baudrate = 460800
# flow_control = "software"  # none, software, or hardware
# listen = "0.0.0.0:8099"
# state = "/opt/var/lib/zhub/state.json"
[log]
# file = "/opt/var/log/zhub.log"
# level = "info,ziggurat_driver=warn"

[ota]
block_delay_ms = 250
busy_block_delay_ms = 350
max_block_size = 50
idle_timeout_seconds = 600
```

The OTA idle timeout defaults to 10 minutes. Known slow OTA clients have
longer minimums: 30 minutes for Legrand, and 60 minutes for Robert Bosch GmbH
and SONOFF image type 8199. The transfer still has a four-hour session limit.

The web UI saves MQTT, Matter enablement, availability, permit-join duration,
the log filter, and OTA preferences to this TOML file. Web changes apply
immediately. For manual TOML edits, stop Zhub, edit the file, and start it
again. Adapter and listen settings apply at startup. Settings shows the
file path and active startup overrides. When the log filter has an override,
the log page displays it and disables the selector.

On upgrade, Zhub imports saved preferences into `[settings]` and `[log]`.
The file can contain the MQTT password and is written owner-only. Zigbee
network and device state, web authentication, Matter pairing records, and
the installed radio's UART configuration stay with the state files. The state
snapshot also carries compatible preferences for backup and rollback. Restoring
a backup restores these preferences without replacing the destination's
adapter, web listen address, or OTA configuration.

Each block interval accepts 50–5000 ms. The effective busy interval is at
least as long as the normal interval. The default block size limit accepts
10–64 bytes, with device requests and manufacturer-specific limits still
applied. The inactivity timeout accepts 10–3600 seconds. The OTA transfer
timer starts with the first valid block request for sleepy devices.

The bridge publishes retained health data on `<base_topic>/bridge/health` on connection and every 10 minutes. It includes Zigbee2MQTT-style system,
process, MQTT and device metrics, plus zhub's radio timeouts and offline counts.

The service writes to `/opt/var/log/zhub.log` and keeps one previous file
(`zhub.log.1`), rotating at 1 MiB while it runs. Process exits and stderr go to
`zhub.log.service`. `--sniff` logs MAC command frames for diagnostics (the
radio does not acknowledge frames while sniffing; use it only briefly).

## Backup and restore

In **Settings → Backup & Restore**, use **Download backup** to save a ZIP to your
computer. It contains the Zigbee network and device state, zhub settings, groups,
scene records, and Matter controller records when present. Keep this file private
because it contains network credentials.

To restore, select the ZIP to see its date and contents, then choose **Restore backup**.
Zhub saves the previous state before applying the backup during restart. The previous
archive is kept as `.last-restore/before-restore.zip` beside the state file. A Zigbee-only
ZIP can be restored with Matter disabled. If the destination has Matter disabled, a
restore leaves it disabled and keeps any Matter records included in the archive.
