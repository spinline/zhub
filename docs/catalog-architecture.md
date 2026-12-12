# Device catalog implementation plan

The legacy loader parses all profile bodies at startup and keeps them for the
life of the process. It scans manufacturer and model strings on each lookup.
Compiled features borrow their strings and enum tables from that permanent
storage, and device views copy those references into web and MQTT events.
Removing a profile from the loader alone would therefore leave outstanding
references.

1. Give compiled definitions, features and queued events safe shared ownership.
   Keep native constants and the existing Zigbee, MQTT and Matter handlers.
   Index legacy JSON with offsets and load individual profiles through a bounded
   cache. Treat a catalog replacement as a new generation.
2. Preserve legacy local overrides, bundled catalog matches and the native and
   generic fallbacks. Verify exact manufacturer and model matching, including
   the bundled thermostat's identification before its model arrives.
3. Build an AST-based Zigbee2MQTT compiler on the existing Tuya importer.
   Reproduce the checked-in generated profiles and report every unsupported
   converter or incomplete definition. Enable only fully translated profiles.
4. Produce release artifacts with source revision, license and checksums. Use a
   pinned input for reproducibility and keep production device overrides local.
5. Expose catalog summary and device provenance through the authenticated web
   API and verify an imported catalog before an atomic replacement. Retain one
   previous generation for rollback.
6. Measure startup and lookup costs with 100, 1,000, 5,000 and 10,000 profiles.
   Run the existing Matter-on and Matter-off regression suites and check Linux
   targets independently. Report the hardware and measurement boundaries.

## Runtime and update format

The existing JSON profile schema supplies each packed profile body. The package
has a small header with source commit, version and license, followed by sorted
20-byte index records and the JSON bodies. Lookup binary-searches the file index
and checks the exact model and manufacturer before using a hashed match.
Zhub keeps up to 32 compiled profiles per catalog. Paired devices and in-flight
events may keep an active shared definition alive after its cache entry expires.

The legacy JSON file retains its existing 1 MiB limit. It is indexed a profile at
a time on startup and preserved on disk. Use a packed file for a large catalog.
Selection order is custom local, bundled, native Rust, generated and generic.
Unchanged entries from the old Tuya pack follow the installed catalog when
it contains their exact fingerprint. Otherwise the legacy copy supplies the
profile. Stock copies are excluded from the custom override count. The
existing Zigbee state and Matter pairing data have the same format.

The authenticated uploader accepts packages up to 64 MiB. It stages the upload
beside the active file, verifies its SHA-256 and validates all records before
renaming it into place. The previous package can be restored from Settings.
The SHA-256 verifies integrity against the value from the release. Keep source
and checksum together when transferring the package to an offline hub.

## Build and verify a catalog

Run these commands on a development or CI machine. Zhub's runtime remains a
native binary.

```sh
npm ci --prefix tools/tuya-catalog --ignore-scripts
node --test tools/tuya-catalog/import.test.mjs tools/z2m-compiler/compiler.test.mjs
node tools/z2m-compiler/compiler.mjs build /path/to/zigbee-herdsman-converters catalog-artifacts
zhub --catalog-validate catalog-artifacts/device-catalog.zpc
```

The workflow uses the `Z2M_CONVERTERS_REVISION` pinned in
`.github/workflows/device-catalog.yml`. It checks for an unpublished catalog
version on relevant pushes to `main` and on the weekly schedule. Once validation
passes, the workflow publishes the package, checksum, source license and reports.
The full inbound and outbound comparison reports are published as gzip files.
Use `publish: false` in a manual dispatch to run validation without a release.

The compiler reads the TypeScript AST without executing converter code. The
automatic path covers recognized Tuya datapoint mappings and a conservative
subset of Modern Extend. Custom functions, advanced configuration, cluster
commands and unrecognized endpoint mappings are reported for manual work.
The compiler generates Tuya profiles from upstream TypeScript. Migration tests
use the legacy Tuya snapshot. Runtime validation also checks declared writes
and read conversions against Zhub's encoders with simulated values.

## Measured lookup costs

Release build with Matter disabled, Apple Silicon macOS. Each package contains
copies of an existing 17-feature relay profile with distinct fingerprints.
Each row is the median of five processes. Peak RSS is from `wait4`. Cache-miss
time averages 100 to 1,000 distinct lookups with the OS disk cache left intact.
Cache-hit time averages 100,000 repeated lookups. These runs isolate the
catalog path from the hub, radio and Matter.

| Profiles | Package bytes | Peak RSS (MiB) | Open (µs) | Cache miss (µs) | Cache hit (ns) |
|---:|---:|---:|---:|---:|---:|
| 100 | 316,314 | 7.03 | 20 | 13.36 | 11.69 |
| 1,000 | 3,162,114 | 7.05 | 24 | 14.95 | 12.80 |
| 5,000 | 15,810,114 | 7.09 | 23 | 15.81 | 12.80 |
| 10,000 | 31,620,114 | 7.05 | 21 | 16.33 | 12.99 |

Create the fixtures with `node tools/z2m-compiler/benchmark.mjs /tmp/zhub-benchmark catalog-artifacts/catalog.json`
and run `zhub --catalog-benchmark` with a generated package path. To measure
production memory separately, sample the running hub on the target host.

## Compatibility audit and catalog changes

A build reports AST-recognized definition objects, unique model/manufacturer
keys, conversion outcomes per brand and the most common blockers. A source
definition can generate several rows, and a definition with a dynamic identity
can produce an unresolved row. The count of rows therefore differs from the
count of device definitions. The report counts existing manually selected
profiles separately from new automatic conversions.

A model-only generated profile is withheld when a recognized specific
manufacturer variant for its model cannot be converted. Exact converted
variants keep their own profiles. Manual, bundled and native definitions keep
their existing priority. The negative LRU holds at most 64 bounded keys per
catalog. An I/O or parse error never populates that cache. Update and rollback
open a fresh catalog generation with empty caches.

Upload and rollback compare the previously selected profile bodies with the new
ones. Zhub republishes only the affected paired devices. MQTT's discovery diff
updates configurations and removes obsolete retained configurations known to
the running bridge. Catalog changes preserve stored Zigbee and Matter identity.
Review the reporting and binding tabs before explicitly changing configuration
on a paired device.

In **Settings → Device catalog**, use **Check GitHub Releases** to view the
published version and changes against the preceding release, then choose
**Install from GitHub**. The version includes both the upstream revision and a
digest of the compiler inputs. Zhub uses the host's `curl` and trusted CA
certificates to query only the public Zhub repository on GitHub's HTTPS API
and stream its catalog asset to a temporary file. It checks the asset size,
GitHub's SHA-256 digest and the catalog version before applying the same atomic
installation and rollback mechanism as local uploads. On Entware, the web
service's PATH must include the directory containing `curl`. Manual local
packages still work offline.

## Native Extend

Profiles may combine `extends` and explicit `features`. A module expands to
the same Rust `Feature`, `Source` and command types as built-in profiles. The
catalog loader keeps the existing fingerprint priority and caches the
compiled definition. The ZPC index and lookup are unchanged. Older catalogs
remain readable by the new loader.

```json
{
  "model": "Example-Dimmer",
  "vendor": "Example",
  "description": "Dimmable white light",
  "card": "light",
  "extends": [
    {
      "type": "light",
      "brightness": true,
      "effect": true,
      "power_on_behavior": true,
      "color_temp": {"min": 153, "max": 500, "startup": true}
    }
  ]
}
```

Available modules are `light`, `on_off`, `temperature`, `humidity`, `battery`,
`occupancy`, `illuminance` and `identify`. Optional reporting parameters use
the existing `min`, `max` and `change` format. A light accepts separate
`on_off_report` and `brightness_report` parameters and an optional `report`
inside `color_temp`. Omit reporting to leave it unconfigured. Native features
share the existing web, MQTT, binding, reporting and Matter paths. Validation
rejects overlapping feature keys or attributes, unsupported parameters and
out-of-range light values. A package using `extends` requires this version of
the loader.

The compiler translates a bounded subset of upstream white-light definitions
including standard Identify-cluster trigger effects, brightness and color
temperature. RGB/XY/HS, vendor effects and multi-endpoint lights still
require separate mappings. Arbitrary
JavaScript and unknown spreads are rejected. Counts describe the features
mapped by the compiler, with physical device testing tracked separately.

## Compare incoming and outgoing Zigbee frames

Build the reference from the exact catalog source commit. The upstream pnpm
lockfile pins the converter and herdsman dependencies. Both the build and test
verify the source revision, and the coverage report records the two package
versions. A different source revision or changed dependency stops the run.

```sh
node tools/z2m-compiler/prepare-reference.mjs /path/to/upstream
node tools/z2m-compiler/differential.mjs catalog-artifacts/device-catalog.zpc catalog-artifacts/differential.json /path/to/upstream
```

For incoming fixtures, the real converter and the hub consume the same bytes.
The suite includes hand-written cases and representative frames generated from
known standard catalog attributes. It compares the MQTT payload, excluding
only duplicate native light keys when an MQTT alias is present.

Outgoing fixtures send the same MQTT values through the real toZigbee
converter and Zhub's production MQTT plan or attribute/DP encoders. The mock
endpoint serializes the actual reference payload with zigbee-herdsman.
Comparison preserves the endpoint, cluster, frame type, command, manufacturer,
command order and all payload bytes except the Tuya transaction sequence. The
suite generates boundary inputs for selected writable numeric properties.
Coverage is reported per fingerprint and property. It covers the selected fixtures,
including simulated multi-message metering, and does not imply physical
testing or complete per-profile coverage.

## Writing declarative values

A numeric `transform` is read-only unless the feature is writable and declares
an independent `encode` sequence with explicit logical min/max bounds.
Decode operations still use `operations`. Encode supports up to eight
`inverse_scale`, `round`, `signed_bits`, `merge_bits` and `if_equal` steps.
`merge_bits` preserves the surrounding bits of an explicitly supplied constant
word. `then: null` in an encode condition rejects that input. Final integers
must also fit the ZCL attribute or Tuya datapoint's native wire type. Existing
enum tables continue to map symbolic values to typed integers.

## Endpoint attributes, meters and IAS

A catalog ZCL attribute can declare an endpoint ID in `zcl.endpoint`. Zhub
uses it for incoming reports, reads, writes and reporting. The compiler
handles explicitly named attributes on literal endpoint maps. The standard
light and general Matter routing keep their existing device-level identity.

The `electricity_meter` module accepts power, voltage, current, energy,
frequency and power factor measurements. Each can use a configured fixed
ratio or the standard Zigbee scale attributes. Zhub reads scale attributes
before reading measurements and retains valid factors by endpoint and cluster.
Missing or zero factors never produce measurements. The meter module also
reads factors before configuration when the reporting threshold is given in
physical units. It converts the threshold to wire units and skips values
without a valid scale or outside the ZCL data type. Explicit raw thresholds
and fixed ratios are supported. The compiler handles single-phase AC and
delivered energy. Metering instantaneous demand, DC and three-phase variants
are still excluded from automatic conversion.

The `relay_bank` module binds each state and power-on behavior property to an
explicit endpoint. MQTT uses Zigbee2MQTT's `state_<channel>` property and
suffixed timing keys for On with Timed Off. Named channels retain their MQTT
names and route their reports and commands independently. The supported
default-response quirk is carried as device metadata.

The `remote_on_off` module binds the On/Off client cluster on the declared
endpoints. It publishes standard On, Off, Toggle and Off with Effect as
button actions with the source endpoint suffix and APS action group, when
present. Level and color remotes with additional converter rules remain
outside automatic conversion. Catalogs using these options require Zhub 0.1.2.

The `ias_zone` module maps basic alarm, tamper and battery bitmap flags to
Zigbee2MQTT property names, including inverted contact alarms. Timer-based
alarms and manufacturer-private flags remain outside automatic conversion.

Catalog metadata version 2 records the minimum Zhub version, required
capabilities, compiler revision and upstream commit. The release check reads
compatibility before downloading; local install and rollback use the same
metadata validation. Catalogs with legacy metadata are still readable.

## Standard light color and manufacturer options

A native light can declare `color: {xy, hs, enhanced_hue, apply_red_fix}`
and a separate `color_report` interval. The native engine retains the active
color mode and merges partial reports. RGB, XY, hue/saturation and brightness
commands share the MQTT light planner. The color-temperature lookup is
read-only binary data derived from the MIT-licensed upstream table identified
in `NOTICE`. Each entry stores little-endian X and Y as two 64-bit floats at
10 K intervals starting at 1000 K.

An explicit `philips_effects` module exposes Hue effects and reads the
effect-state subset of Philips2. The `ikea_off_transition` flag applies IKEA's
firmware-dependent rule for a second OFF command. Automatic conversion still
withholds vendor wrappers using behavior beyond those modules, including Hue
gradients and IKEA's unfreeze and announce paths.

Static white-label metadata can update the displayed name, vendor and
description for an already identified device. Labels do not supply the
model/manufacturer key, and a label requiring a more specific fingerprint
than the runtime index can represent is rejected.

## Exposes and converter validation

The catalog workflow runs a parity audit after building the exact upstream
revision recorded in the ZPC package. To reproduce the audit locally:

```sh
node tools/z2m-compiler/prepare-reference.mjs /path/to/zigbee-herdsman-converters
node tools/z2m-compiler/parity.mjs catalog-artifacts/device-catalog.zpc \
  /path/to/zigbee-herdsman-converters catalog-artifacts
```

Keep the corresponding `catalog.json` next to the ZPC file. The audit verifies
that JSON reproduces the packed artifact. A test-only Rust harness opens the
package with the normal loader and gets each profile's MQTT Exposes from the
production serializer. Zigbee2MQTT resolves the same fingerprint and evaluates
the prepared definition in synthetic router and end-device contexts.

The audit compares access bits, value types, ranges, steps, units, choices,
presets, endpoint mappings and nested schemas. The normalized MQTT aliases are
listed in `parity-schema.mjs`. Platform link-quality information and additional
Zhub features are tracked separately. A device's percentage uses reference
fields as its denominator.

Generated inputs exercise the production state decoder and command planners
against the actual upstream converters. Results retain wire identifiers,
endpoints, manufacturer codes and payload bytes. The setup audit captures
upstream reads, writes, reporting and bindings against Zhub's interview
planning. Exposes that depend on device responses, additional converter inputs,
and unhandled manufacturer hooks are recorded as remaining coverage gaps.
These simulations use synthetic endpoint descriptors and selected meter
factors. Hardware verification is tracked separately.

`parity.md` provides per-profile results, brand totals and the most frequent
findings. `parity.json` includes field-level diagnostics and converter
coverage, while `parity-inbound.json` and `parity-outbound.json` hold the
actual test inputs and outputs. Compiler results use **Fully converted** for
successful translation. **Fully Supported** is reserved for profiles that
meet the separate Exposes and converter criteria. The established differential
fixtures continue to gate releases. New audit mismatches remain in the report
so existing profiles can keep shipping while gaps are fixed.

### Automatic Tuya coverage for every catalog build

The normal audit, including the catalog workflow, automatically generates
SET cases for eligible numeric Tuya datapoints on every fingerprint that uses
them, including newly added profiles under other brand names. Each case
exercises Zhub and the pinned upstream converter with the fingerprint's
endpoint and datapoint. The normal GET, SET and STATE checks, plus Configure,
OTA and lifecycle requirements, continue to apply.

The exhaustive SET generator is limited to 100,001 values per feature and
350,000 extra values per profile. Unexpanded grids are reported with a reason.
The catalog workflow supplies the compiler report via `--catalog-report` to
list newly added Tuya fingerprints with their validation results and blockers,
including when the upstream revision changed.
The audit does not treat samples as full coverage.

Use `--vendor Tuya` for a Tuya-only audit. An optional `--coverage-baseline`
from the same upstream build compares support across catalog versions. It
does not influence which cases are generated. New fingerprints have their own
results and remaining blockers. The comparison fails if any previously Fully
Supported Tuya fingerprint regresses or disappears.

Use `--model` and `--manufacturer` to run the same checks on selected profiles
during development. Focused reports identify their filters and cannot serve as
the baseline for a full Tuya comparison.

```sh
node tools/z2m-compiler/parity.mjs catalog-artifacts/device-catalog.zpc \
  /path/to/zigbee-herdsman-converters tuya-expanded \
  --vendor Tuya --coverage-baseline previous-artifacts/parity.json
```

For a single Tuya fingerprint during development, use a separate output
directory so the scoped reports do not replace a full audit:

```sh
node tools/z2m-compiler/parity.mjs catalog-artifacts/device-catalog.zpc \
  /path/to/zigbee-herdsman-converters /tmp/zhub-parity-one \
  --vendor Tuya --model TS0601 --manufacturer _TZE200_rbbx5mfq
```

Drop the model and manufacturer filters to verify all Tuya profiles. Reuse the
built upstream checkout, the existing packed catalog when its contents have
not changed, and a stable `CARGO_TARGET_DIR` to keep Rust build artifacts warm.
CI runs the unfiltered release audit. The representative differential suite
runs once per invocation and its results are used across all audit batches.

Use `--profiles <fingerprints.json>` to run a group of exact fingerprints in
one invocation. The file is a JSON array such as
`[{"model":"TS0601","manufacturer":"_TZE200_rbbx5mfq"}]`. Use
`"manufacturer":null` for a model-only profile. The audit fails if a listed
profile is missing, duplicated, or excluded by an additional filter such as
`--vendor Tuya`. The report records the selected fingerprints.

To select newly added and modified profiles automatically, build the catalog
with the previous `catalog.json` as the comparison input. Use the new compiler
report with `--changed-from-report`.

```sh
node tools/z2m-compiler/compiler.mjs build /path/to/zigbee-herdsman-converters \
  catalog-artifacts previous-artifacts/catalog.json
node tools/z2m-compiler/parity.mjs catalog-artifacts/device-catalog.zpc \
  /path/to/zigbee-herdsman-converters /tmp/zhub-parity-changes \
  --vendor Tuya --changed-from-report catalog-artifacts/report.json
```

## Vendor adapters and Rust test data

The compiler reads Hue light limits, wall switch fingerprints, SONOFF thermostat
capabilities and custom ZCL attributes from the pinned TypeScript source.
The native Hue adapter retains the original UI and wire behavior for LWA017,
LTA009 and LTA005. Changes to reviewed JavaScript hooks require a new review.
The compiler reports unsupported behavior separately from catalog inclusion.

Standalone Rust tests read a small generated ZPC sample from
`tests/fixtures/automatic.zpc`. Neither release compilation nor the gateway
reads this sample. CI compares it to the new compiler output. After reviewing
upstream changes and the regression report, regenerate it with
`node tools/z2m-compiler/test-fixture.mjs catalog-artifacts --write`.
