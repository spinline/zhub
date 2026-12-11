# Zhub 0.2.1 · Public beta

- Catalog updates now read a separate, checksum-verified manifest. Release notes are easier to read on phones.
- Zhub checks newer compatible catalogs first and continues to accept the original catalog format.
- Upgrade from 0.2.0 to keep receiving automatic catalog updates. Existing local catalogs and paired devices stay in place.

Back up your hub before upgrading. This beta requires a compatible OpenThread RCP radio. The Matter bridge is uncertified.

# Zhub 0.2.0 · Public beta

First packaged Linux release. Includes the Matter bridge, disabled by default on new installations. Use a Silicon Labs OpenThread RCP radio. See the [installation guide](https://github.com/spinline/zhub/blob/main/docs/installation.md) before replacing an existing service.

- Downloadable static binaries for ARM64, AMD64 and big-endian MIPS32r2.
- Optional first-run guide, independent browser sessions and durable password changes. Existing passwords still work. Sign in again after restarting the hub.
- Catalog retries after network outages, additional Tuya datapoint support and numeric preset controls.
- Safer Entware restarts, systemd support and executable rollback.

Back up your network before upgrading. Do not interrupt a running OTA transfer. The Matter bridge is uncertified. Catalog releases are separate from application releases.
