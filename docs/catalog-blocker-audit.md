# Zigbee2MQTT catalog blocker audit

The audit uses upstream revision
[`0d298966f58b`](https://github.com/Koenkk/zigbee-herdsman-converters/tree/0d298966f58bc0701657e3b369582c948f9ea6f3).
It found 4,738 source definitions, 4,927 distinct blocked model/manufacturer
pairs, and 168 definition rows whose device identity the compiler could not
resolve. The catalog still contains all 2,142 baseline profiles. Variant
fingerprints explain why the number of blocked pairs can exceed the number of
definitions. The audit examines converter references statically.

## Shared implementation priorities

The affected column counts distinct fingerprints for each converter across its
diagnostics. The sole observed column counts those with exactly one recorded
Modern Extend conversion issue and one source definition for that fingerprint.
Counts can overlap across rows and are upper bounds. A candidate still needs
to compile, validate, and pass representative Zigbee comparisons.

| Priority | Converter | Affected | Sole observed | Implementation scope |
| --- | --- | ---: | ---: | --- |
| 1 | `forcePowerSource` | 129 | 21 | Small. A validated metadata override for discovery. Preserve descriptor-derived receiver availability, sleep handling, and routing. |
| 2 | `light` | 83 | 33 | Small to medium for `levelConfig`. It appears in 21 sole-issue option sets, one of which also uses named endpoints. Reuse the existing IKEA Level Control mappings. Test startup level, on-level and execute-if-off independently. Named light endpoints and color mode combinations need separate implementation. |
| 3 | `electricityMeter` | 78 | 16 | Medium. Thirteen sole-issue candidates require Smart Energy Metering instantaneous demand. Extend the existing multiplier/divisor, signed-value and reporting paths. |
| 4 | `battery` | 144 | 13 | Small for `lowStatus`, present in eight sole-issue option sets. Voltage-to-percentage curves form a separate group of five. Validate low-battery bit decoding and change thresholds. |
| 5 | `commandsLevelCtrl` | 90 | 8 | Small to medium. Reuse remote binding and action dispatch for Level Control move, move-to, step and stop. Five sole-issue profiles use default options and three name endpoints. |
| 6 | `windowCovering` | 60 | 21 | Medium to large. Implement lift/tilt, direction and position reporting together with open/close/stop. Twenty-one sole-issue profiles use controls with optional reporting. |

Three isolated compiler probes measured how many additional profiles reach
candidate generation when one option is temporarily bypassed. These temporary
packages were used only to count the remaining blockers.

| Bypassed in probe | Additional candidates |
| --- | ---: |
| `forcePowerSource` | 20 |
| Standard `light.levelConfig` | 20 |
| `battery.lowStatus` and its reporting config | 8 |

Each probe preserved the 2,142 existing profiles. The omitted behavior still
needs implementation before those candidates can be distributed.

The largest classes are explicit `exposes` (1,546), `fromZigbee` (1,502),
`toZigbee` (1,446) and `configure` (1,179) within the standard path.
These are definition fields, not individual converter implementations.
Tuya's `tuyaBase` appears on 1,570 blocked fingerprints, `raw` on 838,
and `lookup` on 666. These are references. Existing support for a helper
does not remove separate datapoint, endpoint, setup or converter blockers.
Implementing a blanket `tuyaBase` translation would conflate those cases.

ZCL dictionary extensions are useful across several converters. Unknown
attributes appear in 197 `numeric` and 135 `enumLookup` fingerprints;
only two and four respectively have that as the sole observed issue.
Select concrete clusters and attributes instead of permitting arbitrary
manufacturer commands.

## Reproduction and release checks

```sh
npm ci --prefix tools/tuya-catalog --ignore-scripts
node tools/z2m-compiler/compiler.mjs audit /path/to/upstream blocker-audit.json
node tools/z2m-compiler/compiler.mjs build /path/to/upstream catalog-artifacts
node tools/z2m-compiler/regression.mjs verify \
  tools/z2m-compiler/regression-baseline.json catalog-artifacts/catalog.json
```

The audit reports every independently inspected Modern Extend call, including
later blockers on a definition. An unresolved extension list still prevents
inspection of those calls. The Tuya path reports its first rejected conversion
stage and separately inventories explicit converter references. None of the
audit output becomes a generated catalog profile.

The release workflow compares all protected fingerprints and SHA-256 digests of
their canonical profile JSON. New profiles are allowed and profile object key
order is ignored. Intentional changes to a protected profile require a reviewed
baseline update. The release workflow also retains the packed catalog and
Zigbee differential checks for runtime behavior.
