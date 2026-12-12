# Install Zhub on Linux

Use a trusted LAN. Verify the CPU with `uname -m`. Select **amd64** for x86_64, **arm64** for aarch64 and **mips** only for a compatible big-endian MIPS32r2 soft-float system. MIPSel, ARMv7, macOS and Windows need different builds. Check the [radio](hardware.md) first.

## Download and verify

Run on the target or transfer both files from a trusted computer. On Entware install curl and CA certificates for HTTPS. Allow space for the unpacked binary, its previous version, state, logs and any firmware images.

```sh
set -e
arch=arm64  # change to amd64 or mips
base=https://github.com/spinline/zhub/releases/latest/download
file=zhub-linux-$arch.tar.gz
curl -fL --proto '=https' --proto-redir '=https' "$base/$file" -o "$file"
curl -fL --proto '=https' --proto-redir '=https' "$base/SHA256SUMS" -o SHA256SUMS
grep "  $file$" SHA256SUMS | sha256sum -c -
tar -xzf "$file"
cd "zhub-linux-$arch"
```

Use the official release URL. Checksums detect damaged downloads. They do not authenticate a third-party mirror.

## Install or upgrade

For existing SONOFF and Hue installations, [check the device catalog before upgrading](catalog.md#sonoff-and-philips-profiles). Back up your network via **Settings → Backup & Restore** and save your TOML separately. Finish active OTA transfers. Review local service overrides before upgrading. Run **one** command as root from the extracted folder.

| Host | Command |
|---|---|
| Entware | `sh install.sh entware` |
| systemd | `sh install.sh systemd` |

The installer deploys to `/opt/bin/zhub`. It checks the executable before stopping the old service and preserves the previous executable and service. It checks process status twice during startup. Verify radio connectivity and device control yourself. Service status alone cannot confirm either.

Enable the **USB to Serial Port Converters** component on Keenetic. The default serial device is `/dev/ttyUSB0`. For a different path or serial settings, copy the supplied example to `/opt/etc/zhub.toml` only if absent and edit the [configuration](configuration.md). Entware defaults to 460800 baud with software flow control. The standalone executable defaults to 921600 with no flow control.

Open `http://<host>:8099`. Set an optional password under Settings. Restore an existing backup before pairing new devices. Joining only opens on request.

## Roll back the executable

Run `sh install.sh entware rollback` or `sh install.sh systemd rollback` from the extracted package. This swaps application and service versions. It leaves the current data and catalog in place. Use the separate [backup](configuration.md#backup-and-restore) and [catalog](catalog.md) recovery controls if needed.
