# Troubleshooting

| Symptom | What to check |
|---|---|
| Browser cannot connect | Check LAN access and the listen address. Run `/opt/etc/init.d/S99zhub status` or `systemctl status zhub`. Check `/opt/var/log/zhub.log.service` or `journalctl -u zhub`. |
| Dongle firmware screen appears | Confirm the serial path, cable, flow control and RCP firmware. Stop any other process that owns the radio. Never flash an image for a different board. |
| Battery device will not join | Try joining through a powered Zigbee router such as a Hue bulb. Some TRVZB units fail direct association. |
| No catalog after setup | Verify curl, CA certificates, system clock, DNS and free space. Failed checks retry after one minute with exponential backoff up to one hour. Manual installation is in Settings. |
| Device pairs with generic controls | Check the exact model and manufacturer against [the catalog](devices.md). Compare the installed and released catalog versions. |
| No devices in Home Assistant | Check broker credentials, base topic, discovery flag and prefix. Verify the bridge state before re-pairing devices. |
| Forgotten web password | Stop the service, run the same executable with its original configuration and `--reset-ui-password` on a trusted LAN, stop it cleanly, then restart the service. |
| Upgrade failed | Check free space, architecture and service logs. Follow [rollback instructions](installation.md#roll-back-the-executable). Never delete state to fix an upgrade. |

## Known limitations

Matter is experimental. ARM64 and AMD64 need validation on each target host. A Zigbee2MQTT integration can depend on unsupported bridge commands. Device support varies by fingerprint and firmware. Include a redacted log and exact versions when reporting an issue.
