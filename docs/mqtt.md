# MQTT and the web API

## Web controls and MQTT bridge

Device details and group scenes use the same mobile dialog controls. The main
pages show their contents when the data is ready and offer **Retry** if loading
fails. The light cards show the latest brightness reported to zhub as a percentage.
**Exposes** shows that level in Zigbee units. Setting a nonzero brightness on a
light that is off turns it on at the requested level.

**Identify** appears on a group card when a member supports it. A compatible MQTT
client, such as Homey's Zigbee2MQTT app, can send `{"identify":"identify"}` to
`<base_topic>/<group-name>/set`. Zhub sends one native Zigbee Identify command for
three seconds.

The MQTT base topic defaults to `zigbee2mqtt`. Homey's bridge controls use
`<base_topic>/bridge/request/permit_join` to open or close joining and
`<base_topic>/bridge/request/restart` to request a Zhub restart. On Keenetic the
Entware service starts Zhub again. For other Linux hosts, run Zhub under a
supervisor that restarts it after a clean exit if you use this command.

MQTT uses one topic segment for each device or group name. Zhub replaces `/`,
`+` and `#` with `_`. New names must be unique after that conversion. Rename any
existing duplicates so MQTT commands resolve to a single target.

MQTT broker on the router (optional; Home Assistant or another automation platform connects
to it): Entware's `mosquitto-nossl` (no TLS, ~110 KB) with `deploy/mosquitto.conf`, which
listens on the home network and localhost only and requires a password. This build stores
passwords in plain text, so the file is readable by the broker user only:

```sh
opkg install mosquitto-nossl
cat deploy/mosquitto.conf | ssh -p 222 root@192.168.1.1 'cat > /opt/etc/mosquitto/mosquitto.conf'
# on the router: one line per user, "name:password"
mkdir -p /opt/var/lib/mosquitto && chown nobody:nobody /opt/var/lib/mosquitto
umask 077; echo "zhub:<password>" > /opt/etc/mosquitto/passwd; chown nobody:nobody /opt/etc/mosquitto/passwd
/opt/etc/init.d/S80mosquitto restart
```

Then Settings → MQTT in zhub: broker 127.0.0.1, user zhub.
