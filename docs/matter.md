# Matter bridge

Use a Matter-enabled build. Zhub writes Avahi service records under `/tmp/avahi/services`. Configure Avahi to read that directory. Check IPv6 and multicast connectivity between the controller and gateway.

Enable **Settings → Matter**. Open the pairing window and scan the displayed QR code in your controller. Keep pairing codes private. The bridge uses a test vendor ID and controllers can show an uncertified accessory warning. Lights, thermostats and temperature sensors can appear on supported controllers. A group can appear as one light.

When upgrading, preserve the state directory and Matter records. Forgetting controllers requires pairing again. MQTT and the web UI work independently of Matter.
