# Contributing to Zhub

Use the pinned Rust toolchain via rustup and Node.js 22 for compiler development. See [development](docs/development.md) and [catalog architecture](docs/catalog-architecture.md).

```sh
cargo test --locked
cargo test --locked --features matter
npm ci --prefix tools/tuya-catalog --ignore-scripts
node --test tools/tuya-catalog/import.test.mjs tools/z2m-compiler/compiler.test.mjs tools/z2m-compiler/parity.test.mjs
```

Include regression tests for changed behavior. For device work, provide a fingerprint and sanitized examples. Cover both incoming reports and outgoing commands. Distinguish simulated evidence from physical testing. Do not include backups or credentials.

The catalog workflow builds the reference and publishes parity reports. Regenerate the device list with `node tools/release/devices.mjs catalog-artifacts/catalog.json docs/devices.md`. The release workflow builds packages on manual runs. A version tag matching Cargo.toml publishes a prerelease after checks.

## Documentation

Edit the guides in `docs/`. The [Wiki](https://github.com/spinline/zhub/wiki) is generated from these files on pushes to main. Direct edits to generated Wiki pages will be replaced. To preview the pages, run `node tools/release/wiki.mjs target/wiki-preview`.
