# Choosing a gateway

## zhub and Zigbee2MQTT

zhub follows [Zigbee2MQTT](https://www.zigbee2mqtt.io/)'s device model and MQTT interface, but
is built for a smaller machine. Zigbee2MQTT is the mature choice with far wider device
support; zhub trades that for a footprint that fits on a router.

| | zhub | Zigbee2MQTT |
|---|---|---|
| Runtime | One static binary (Rust), no runtime to install | Node.js (22 or later) application with npm dependencies |
| Hardware | Linux hosts, including embedded systems. Tested on Keenetic (MIPS 1004Kc, 256 MB RAM) | Raspberry Pi, PC, NAS, Docker: anywhere Node.js runs |
| Zigbee stack | [Ziggurat](https://github.com/zigpy/ziggurat) on the host; the dongle is only a radio | [zigbee-herdsman](https://github.com/Koenkk/zigbee-herdsman); the stack runs on the adapter |
| Adapter firmware | OpenThread RCP (Spinel) on Silicon Labs EFR32, e.g. SONOFF ZBDongle-E | EmberZNet (Silicon Labs), Z-Stack (Texas Instruments), deCONZ (Dresden Elektronik); ZiGate, ZBOSS |
| Network data | Kept by the host (`state.json`): reflashing or replacing the dongle needs no re-pairing | Kept on the adapter; backup and restore when changing adapters |
| Supported devices | [Browse profiles](devices.md) | [Browse devices](https://www.zigbee2mqtt.io/supported-devices/) |
| Web UI | Built in | Built in (separate frontend package) |
| MQTT | Optional; Zigbee2MQTT topics, payloads and Home Assistant discovery | Required; the main interface |
| Matter | Built-in bridge (optional build feature) | Not built in |
| Groups, scenes and bindings | Yes | Yes |
| Reporting configuration | Yes, on supported Zigbee attributes | Yes |
| OTA firmware updates | Manual from the web UI or MQTT for compatible images in the Zigbee OTA index | Yes |
| Network map | Yes (web UI and MQTT: raw, Graphviz, PlantUML) | Yes |
| Touchlink | Hue factory reset by serial number | Scan, identify and factory reset |
| UI password | Yes (one password) | Yes (auth token) |
| Maturity | New; used in one home | Mature, large community |
