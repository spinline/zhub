# Zhub

**A local Zigbee gateway for Linux routers, single-board computers and servers.**

[![CI](https://github.com/spinline/zhub/actions/workflows/ci.yml/badge.svg)](https://github.com/spinline/zhub/actions/workflows/ci.yml)
[![License](https://img.shields.io/badge/license-Apache_2.0-blue)](LICENSE)
[![Linux](https://img.shields.io/badge/Linux-MIPS%20%C2%B7%20ARM64%20%C2%B7%20AMD64-374151)](https://github.com/spinline/zhub/wiki/Installation)

Pair devices, create scenes and manage your mesh from a web browser. Zhub runs the Zigbee stack on the host and uses a USB radio running **OpenThread RCP** firmware. A single static Rust executable includes the web UI, MQTT integration and optional Matter bridge.

[Download the beta](https://github.com/spinline/zhub/releases/tag/v0.2.0) · [Wiki](https://github.com/spinline/zhub/wiki) · [Installation](https://github.com/spinline/zhub/wiki/Installation) · [Supported devices](https://github.com/spinline/zhub/wiki/Supported-devices) · [Troubleshooting](https://github.com/spinline/zhub/wiki/Troubleshooting)

![Zhub light controls with brightness and color temperature](docs/screenshots/lights.jpg)

## Get started

1. Check your [radio and firmware](https://github.com/spinline/zhub/wiki/Radio-compatibility). Zhub was developed on a Keenetic router with a SONOFF ZBDongle-E. An adapter running EmberZNet or Z-Stack needs compatible RCP firmware before it can run this stack.
2. Choose a Linux package, [verify the checksum and install](https://github.com/spinline/zhub/wiki/Installation). Back up an existing hub before upgrading.
3. Open `http://<host>:8099` on a trusted LAN. Choose **Permit join** and put a device into pairing mode, or restore a Zhub backup.

| Linux host | Download · 0.2.0 beta | Service |
| --- | --- | --- |
| Keenetic MIPS32r2, big-endian, soft float | [MIPS](https://github.com/spinline/zhub/releases/download/v0.2.0/zhub-linux-mips.tar.gz) | Entware |
| 64-bit ARM boards and servers | [ARM64](https://github.com/spinline/zhub/releases/download/v0.2.0/zhub-linux-arm64.tar.gz) | systemd |
| 64-bit Intel and AMD systems | [AMD64](https://github.com/spinline/zhub/releases/download/v0.2.0/zhub-linux-amd64.tar.gz) | systemd |

[SHA-256 checksums](https://github.com/spinline/zhub/releases/download/v0.2.0/SHA256SUMS) · [Release notes](CHANGELOG.md) · [Build from source](https://github.com/spinline/zhub/wiki/Building-from-source)

> **Network access** — The UI password is optional. Until you set it, anyone who can reach the HTTP service can control devices and download sensitive backups. Keep port 8099 private. Use a VPN for remote access.

## What you can do

| Device readings | Groups and scenes |
|---|---|
| ![Sensor readings in light mode](docs/screenshots/devices.jpg) | ![Group controls](docs/screenshots/groups.jpg) |

- **Control devices locally.** Adjust lights, monitor sensors, set thermostat schedules and bind switches directly to groups. [Device controls](https://github.com/spinline/zhub/wiki/Reporting-and-scenes)
- **Connect other platforms.** Use Zigbee2MQTT-style topics and Home Assistant discovery, or pair the experimental Matter bridge. [MQTT](https://github.com/spinline/zhub/wiki/MQTT) · [Matter](https://github.com/spinline/zhub/wiki/Matter)
- **Maintain the network.** Inspect link quality, configure reporting, back up device state and install compatible [OTA firmware](https://github.com/spinline/zhub/wiki/Firmware-updates).
- **Run offline.** Keep network state and the installed catalog on disk. Profiles load on demand. Internet access is needed for online catalog checks and firmware downloads.

## Device support

The [catalog snapshot](https://github.com/spinline/zhub/wiki/Supported-devices) lists **2,351 profiles**. Check the Zigbee model and manufacturer together. Installed coverage depends on your catalog version. Built-in SONOFF and Philips definitions also work on a fresh offline installation.

The compiler translates supported Zigbee2MQTT definitions during development. Zhub needs no Node.js or Python on the gateway. [Catalog releases](https://github.com/spinline/zhub/releases?q=catalog) include simulation reports. A matching profile alone does not establish physical device verification.

[How profiles work](https://github.com/spinline/zhub/wiki/Device-catalog) · [Compare with Zigbee2MQTT](https://github.com/spinline/zhub/wiki/Zhub-and-Zigbee2MQTT)

<details>
<summary>Device details and exposed features</summary>

![Exposes tab with device properties](docs/screenshots/device-exposes.jpg)

Screenshots show the web interface with example data.
</details>

## Before you deploy

Zhub is in beta. Check [known issues](https://github.com/spinline/zhub/wiki/Troubleshooting) before moving a live network. The Matter bridge uses a test vendor ID and is uncertified. Some sleepy devices need a powered Zigbee router for initial pairing.

[Settings and backups](https://github.com/spinline/zhub/wiki/Configuration-and-backups) · [Report an issue](https://github.com/spinline/zhub/issues/new/choose) · [Security](SECURITY.md) · [Contributing](CONTRIBUTING.md)

## Credits

zhub builds on the work of these projects:

- [Ziggurat](https://github.com/zigpy/ziggurat) (Apache-2.0): the Zigbee stack zhub runs
  on, from the zigpy project. `vendor/ziggurat-spinel` is a modified copy of its Spinel
  client (see `vendor/ziggurat-spinel/ZHUB-CHANGES.md`).
- [rs-matter](https://github.com/project-chip/rs-matter) (Apache-2.0): the Rust Matter
  stack behind the Matter bridge.
- [Zigbee2MQTT](https://github.com/Koenkk/zigbee2mqtt) and
  [zigbee-herdsman-converters](https://github.com/Koenkk/zigbee-herdsman-converters) (MIT) by
  Koen Kanters and contributors: the device definitions, feature names and descriptions, and
  the light command behavior are derived from zigbee-herdsman-converters; the MQTT topics
  and payloads follow Zigbee2MQTT so that tools made for it work with zhub.
- [Nerivec's silabs-firmware-builder](https://github.com/Nerivec/silabs-firmware-builder):
  the OpenThread RCP firmware zhub is tested with.

## License

Apache License 2.0, see [LICENSE](LICENSE). Third-party notices are in [NOTICE](NOTICE).
