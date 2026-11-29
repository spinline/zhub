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
Selection order is legacy local, bundled, native Rust, generated and generic.
The existing Zigbee state and Matter pairing data have the same format.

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
node tools/z2m-compiler/compiler.mjs verify-reference /path/to/pinned/tuya.ts
node tools/z2m-compiler/compiler.mjs build /path/to/zigbee-herdsman-converters catalog-artifacts
zhub --catalog-validate catalog-artifacts/device-catalog.zpc
```

The reference revision is in `tools/tuya-catalog/selection.json`. The CI workflow
checks for an upstream revision without a catalog release. It compares the new
catalog with the last published one when available. Manual dispatch can publish
the verified package, checksum, source license and detailed conversion report.

The compiler reads the TypeScript AST without executing converter code. The
automatic path covers recognized Tuya datapoint mappings and a conservative
subset of Modern Extend. Custom functions, advanced configuration, cluster
commands and unrecognized endpoint mappings are reported for manual work.
Existing native device behavior stays available. The 92-profile reference
compares the JSON output field by field. Runtime validation also checks declared
writes and read conversions against Zhub's encoders. These tests use simulated
values and cover no new physical Zigbee devices.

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

Create the fixtures with `node tools/z2m-compiler/benchmark.mjs /tmp/zhub-benchmark`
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
temperature. RGB/XY/HS, vendor effects, multi-endpoint behavior and meter
scaling that depends on device attributes require separate mappings. Arbitrary
JavaScript and unknown spreads are rejected. Counts describe the features
mapped by the compiler, with physical device testing tracked separately.

## Compare raw Zigbee frames with Zigbee2MQTT

The release CI runs a differential suite with the npm-locked
zigbee-herdsman-converters reference. Both sides receive the same frame bytes
and use their normal ZCL or Tuya decoders and model matching. Zhub produces the
actual MQTT state payload. The comparator removes only the duplicate native
`on` and `level` keys when their MQTT aliases are present. It fails on any other
difference and writes both payloads to `differential.json`. The current fixtures
cover standard attributes, private EFEKTA attributes, lights, battery sentinel
values and Tuya datapoints. The signed Tuya fixture pairs a declarative Zhub
profile with the upstream converter's real signed scaling helper. These are
offline tests of incoming frames.

```sh
npm ci --prefix tools/z2m-compiler/reference --ignore-scripts
node tools/z2m-compiler/differential.mjs catalog-artifacts/device-catalog.zpc differential.json
```

The AST resolver accepts module-local constants, static spreads, numeric
arithmetic and nested calls to local expression-bodied helpers. It resolves
known ZCL datatype symbols from the Zigbee Herdsman import. It rejects cycles,
computed property reads and unknown calls. It does not evaluate upstream
TypeScript. Direct raw ZCL numeric writes require an explicit allowed range.
The shared Tuya importer recognizes selected scaling and signed-value helpers.

A read-only numeric field can use `kind.type = "transform"` with up to eight
`operations`. `scale` computes multiply/divide plus offset, `bits` extracts a
bounded field, `signed` interprets a bounded two's-complement value, and
`if_equal` replaces or drops a matching value. Use `then: null` to drop a
sentinel report. Tuya transforms accept VALUE or an explicitly declared
`bitmap: true` wire type. Writes and reporting configuration still require
reversible, typed mappings.
