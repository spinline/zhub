#!/bin/sh
set -eu
base="https://github.com/spinline/zhub/releases/download/$1"
cat <<MARKDOWN
A local Zigbee gateway for Linux with a web dashboard, MQTT and an optional Matter bridge.

### Download for Linux

| Platform | Package |
| --- | --- |
| Keenetic · MIPS32r2 big-endian | [MIPS]($base/zhub-linux-mips.tar.gz) |
| Raspberry Pi · 64-bit ARM | [ARM64]($base/zhub-linux-arm64.tar.gz) |
| Intel or AMD · 64-bit | [AMD64]($base/zhub-linux-amd64.tar.gz) |

[Installation guide](https://github.com/spinline/zhub/wiki/Installation) · [SHA-256 checksums]($base/SHA256SUMS) · [Compatible radios](https://github.com/spinline/zhub/wiki/Radio-compatibility)

### What's new

MARKDOWN
awk '/^# / {if (found++) exit; next} found {print}' CHANGELOG.md
