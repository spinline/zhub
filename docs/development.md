# Development

## Architecture

Following Zigbee2MQTT: the hub knows no device types; devices are defined as data under
`src/devices/`.

- **Definition**: fingerprint (model or manufacturer name), vendor and description,
  card layout, features, extra bindings, time base.
- **Feature**: key, label, description, kind (numeric/binary/enum/schedule), access,
  where it shows in the UI, and its source (a ZCL attribute, a light command or a Tuya
  datapoint). Decoding, writing and the UI schema all come from the same definition.
- **Common building blocks** (`devices/common.rs`): features of the standard clusters;
  devices without a definition get one built from the clusters they offer.
- Configuration (binding, reporting, reads) is derived from the features; writes to
  sleepy devices are queued and performed when the device wakes up.

Prefer shared Native Extend modules and compiler rules. See [catalog architecture](catalog-architecture.md).

### Linux

Build with `cargo build --release --locked`. Add `--features matter` to include the
Matter bridge. Run `target/release/zhub` with the serial port, baud rate and flow
control for your OpenThread RCP firmware. Use `--state` to choose a writable location
for the network state file.

### Keenetic and Entware (MIPS)

`./build.sh` builds in Docker. `./build-native.sh` builds on the host instead (Rust nightly
via rustup, zig 0.15.2 in `.tools/`); it is faster and is the one that fits the Matter build
(rs-matter needs more memory than Docker Desktop's default VM gives).
