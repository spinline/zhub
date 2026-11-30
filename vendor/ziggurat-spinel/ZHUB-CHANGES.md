# Changes in Zhub's Spinel integration

The copies of `ziggurat-spinel` and `ziggurat-phy-spinel` come from
[Ziggurat 81ec8c0](https://github.com/zigpy/ziggurat/tree/81ec8c0519149bd52f7cd114a78ba5c726f23636/crates)
and are unchanged upstream through
[Ziggurat 7dbd47e](https://github.com/zigpy/ziggurat/tree/7dbd47e492f06a19fa4ff1016c14cdff05563043/crates).
They are used through `[patch]` in Zhub's Cargo.toml. Both crates are Apache-2.0.

- `ziggurat-spinel/src/client.rs` records timeout counts and monotonic timing
  for Zhub's network health view across transport reconnects. All command
  responses use Ziggurat's upstream timeout of 2 s.
- `ziggurat-phy-spinel/src/lib.rs` exposes the client for firmware information,
  transmit power, diagnostics, and promiscuous mode.
- The manifests resolve workspace fields and dependencies against the same
  upstream revision and omit dev-dependencies.
