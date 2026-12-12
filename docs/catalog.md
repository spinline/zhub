# Device support

## SONOFF and Philips profiles

The device catalog covers the SNZB-02P and
SNZB-02D sensors and the TRVZB radiator valve. It includes feature descriptions,
measurements, calibration and reporting defaults. The TRVZB profile also defines
external sensor selection, valve settings, boost and timer modes, and weekly
schedule limits. The same package includes Hue White and White Ambiance
lamps and Hue wall switches.

**Upgrading from 0.2.1 or earlier?** Install the catalog containing your model
before upgrading the application. Check for SNZB-02P, SNZB-02D, TRVZB, LTA009,
LTA005, LWA017, RDM001, RDM004 or 9290030171 as applicable. Earlier catalogs
omit these profiles because older applications carried their own copies.
Rolling back to one of those catalogs can remove model-specific controls.
Keep a copy of the compatible package for offline use.

## Tuya device support

The device catalog includes Tuya relays with up to 12 channels, environmental
sensors, presence radars and motion sensors with night lights. Zhub matches
each profile by Zigbee model and manufacturer identifier. Relay profiles
include per-channel countdowns and power-on behavior where available.

On older installations, stock entries in `device-profiles.json` serve as
fallbacks when the installed catalog lacks an exact fingerprint. Custom
local profiles take priority over the catalog.

Tuya profiles are generated during the device catalog build from
[Zigbee2MQTT definitions](https://github.com/Koenkk/zigbee-herdsman-converters/blob/0d298966f58bc0701657e3b369582c948f9ea6f3/src/devices/tuya.ts).
The catalog audit checks Exposes, converter behavior, configuration, lifecycle
events and OTA where applicable.
Hardware testing coverage varies by model.

## Generated device catalogs

**Upgrading from Zhub 0.2.0 or earlier?** [Install the current application](installation.md) to receive automatic catalog updates. The catalog package format is unchanged. Older clients keep the installed catalog and can still import compatible packages manually.

Starting with 0.2.1, Zhub reads compatibility and change counts from `catalog-metadata.json`. The hub validates the manifest and catalog package separately against GitHub asset digests. The release description is for people. Developers can download `validation-reports.tar.gz` for detailed results.

Catalogs with
device-reported color temperature ranges require a Zhub build that advertises
the `physical_color_temp_range_v1` capability. The generated CO₂ profiles use
the `float_measurements_v1` capability to convert reports to ppm and preserve
floating-point reporting thresholds. Standard color profiles retain the active color
mode and merge split X/Y reports. Matching white-label fingerprints can change
the display model and vendor while keeping the original Zigbee identity.

The release reports compare simulated frames against upstream converters. Automatic conversion includes Philips On/Off plugs, Hue light wrappers with supported
options, and IKEA lights. Mixed light groups send color-temperature commands
to the enrolled endpoints using the protocol each light supports. The IKEA module restores reporting and selected
settings after an announce and sends Level Control Stop when a color transition
can leave the light frozen. It also supports IKEA temperature-via-XY variants.
Philips2 atomic control can be opted into for directly addressed Hue lights
that advertise the Philips2 cluster. The Philips extension supports Gradient
colors, styles, fades, named scenes and vendor-specific startup commands.
Standard lights without a fixed color-temperature range read their physical
limits from the Color Control cluster. Until valid limits are available, Zhub
uses the 150–500 mired fallback. Definitions with unresolved converter logic
remain outside the generated catalog.

Zhub starts with the catalog already on disk. On a fresh installation it
uses built-in profiles while checking GitHub Releases in the background. When
online, it installs the latest compatible catalog automatically and checks
again every 24 hours. With an existing catalog, automatic installation also
requires a release published after the local catalog file was installed. This
protects locally installed builds from being replaced with an older release.
GitHub checks require `curl` and working HTTPS certificates. A failed check or
download leaves the current profiles available.

In **Settings → Device catalog**, choose the `device-catalog.zpc` package from
a catalog release, paste the checksum from its matching
`device-catalog.zpc.sha256` file and install it. Zhub checks file integrity,
profile data and supported write mappings before switching catalogs. **Roll back**
restores the preceding catalog. These operations work offline once you have the
files. Paired devices keep their identities and show their selected profile
source in **About**.

Custom `device-profiles.json` overrides, built-in profiles and native Rust
definitions retain their priority. The compiler enables upstream definitions only
when it can translate their behavior. The release report lists partial matches
and custom converters that need a Rust implementation. The development and
benchmark commands are in the [catalog architecture notes](catalog-architecture.md).
