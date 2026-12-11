# Zigbee firmware

## Zigbee device firmware updates

Open a device's **Details → About** panel and choose **Check for update**.
If Zhub finds a newer compatible image, choose **Update firmware**. The radio
must be able to reach the device during the update. For sleepy devices, Zhub can wait for the next wake or OTA query. A short button press can speed this up. Zhub never starts an update automatically
and handles one device at a time.

Zhub streams the firmware from the
[zigbee-OTA index](https://github.com/Koenkk/zigbee-OTA), checks its SHA-512
and Zigbee header, then serves small blocks from a temporary file beside its
state file. The process needs `curl` with working HTTPS certificates and
disk space for the image plus 2 MiB. If it cannot confirm the new version
after a completed transfer, it reports the result as unverified.

For Zigbee2MQTT-style MQTT control, send `{"id":"device name or IEEE address"}`
to `<base>/bridge/request/device/ota_update/check`, `…/update` or
`…/update/abort`. Progress is published under `update` on the normal device
state topic. Custom OTA providers, downgrades and user-defined update schedules are
currently outside this implementation.
