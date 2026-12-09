# Changes in Zhub's Spinel integration

The copies of `ziggurat-spinel` and `ziggurat-phy-spinel` come from
[Ziggurat b846c8e](https://github.com/zigpy/ziggurat/tree/b846c8e7092d3a545561f5bf79f7d50784f28cda/crates).
They are used through `[patch]` in Zhub's Cargo.toml. Both crates are Apache-2.0.

- `ziggurat-spinel/src/client.rs` records timeout counts and monotonic timing
  for Zhub's network health view across transport reconnects. All command
  responses use Ziggurat's upstream timeout of 2 s.
- `ziggurat-phy-spinel/src/lib.rs` exposes the client for firmware information,
  transmit power, diagnostics, and promiscuous mode.
- The manifests resolve workspace fields and dependencies against the same
  upstream revision and omit dev-dependencies.
