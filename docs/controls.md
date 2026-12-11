# Device controls

## Reporting

Open a device's **Reporting** tab and select an attribute. The minimum interval limits
how often reports are sent. The maximum interval controls how long the device can go
without sending a report. For numeric attributes the change threshold is shown in the
attribute's unit, such as °C or W. Supported attributes depend on the device and its
firmware.

During the initial interview, zhub tries to read the device's settings before applying
its own defaults. **Restore initial settings** uses the values read at that point when
available. **Restore defaults** uses zhub's device definition. For paired battery devices,
missing settings are read at the next wake-up. Pending changes also wait for the
device to respond. Confirmed settings are saved with device state and shown immediately
when the tab opens.

TS011F variants that use polling expose **Measurement polling interval**. The default
is 60 seconds and `-1` disables periodic reads.

The MQTT bridge accepts Zigbee2MQTT-style `bridge/request/device/reporting/read` and
`bridge/request/device/reporting/configure` requests under the configured base topic.
The configure response includes `data.pending: true` when the change is queued for a
sleeping device. MQTT change thresholds use raw Zigbee attribute units.

## Scenes

Lights with a Scenes server (`0x0005`) can keep their settings on the device.
Open a device's **Scenes** tab (choose its endpoint and device/group scope), or
use **Scenes** on a group card. **Store current state** captures the lights as
they are without changing their output. **Specify values and transition** writes
only the supplied light attributes. A group may store different values and
transition times on each member; recalling it sends one group command.

The MQTT interface follows Zigbee2MQTT. Publish one operation per message to
`zigbee2mqtt/<device-or-group-name>/set`:

```json
{"scene_store": {"ID": 1, "name": "Normal"}}
{"scene_add": {"ID": 2, "name": "Night", "state": "ON", "brightness": 38, "color_temp": 400, "transition": 0.2}}
{"scene_recall": 2}
{"scene_rename": {"ID": 2, "name": "Evening"}}
{"scene_remove": 2}
{"scene_remove_all": ""}
```

`scene_store`, `scene_recall` and `scene_remove` also accept a bare numeric ID.
The ID range is 0–255; ID 0 in device scope (group 0) is reserved. For a
multi-endpoint device, pass `ep` in the operation object. To modify just one
member's entry in a group scene, send the operation to that device with
`group_id` and its endpoint. It must already be a member of that group.
For example:

```json
{"scene_add": {"ID": 2, "group_id": 3, "ep": 11, "brightness": 80, "transition": 0.2}}
```

`scene_add` accepts `state` (`ON`/`OFF`), `brightness` (0–254), and either
`color_temp` (mireds, clamped to the light's range) or `color` (`#RRGGBB`,
`{"x":0.3,"y":0.3}` or `{"hue":180,"saturation":80}`). Color temperature
is encoded as XY for compatibility with older scene servers, as in Z2M.
Integer transition times use Add Scene (seconds); fractional times use Enhanced
Add Scene (tenths of a second, rounded down, maximum 6553.4 seconds).
An unsupported Enhanced Add is reported as an error. Store Scene preserves the
existing scene's transition. Saving the same ID replaces its previous settings.

Opening the scene list loads Zhub's saved entries. Within the same browser tab,
reopening shows the last loaded list immediately while Zhub refreshes it. Use
**Read from devices** to query the lights and discover scenes, including scenes set
by another controller. Names and confirmed per-endpoint settings are kept in
zhub's state file; MQTT bridge device/group lists include the known scene names.
Management commands check each device's response. Partial group installations
are shown explicitly and cannot be recalled until every current member has
that scene. Retry the operation or read the device tables after an error.
Deleting scenes is scoped to the selected group and endpoint. Changing group
membership may leave a scene incomplete until saved on the new members.

For zauto, zhub also publishes a retained `<base>/bridge/scenes` array of
complete scene predictions (`target`, `id`, `state`, `transition`). This is a
zhub extension. Only attributes set on every group member are predicted;
brightness uses the group's maximum and on/off uses any-on, matching group
state reporting. The payload is published on changes and on broker reconnect.

HTTP API (protected by the existing UI password):

- `GET /api/scenes?target=group%3A3` (or a device IEEE/name, optional `ep` and `group_id`).
- `POST /api/scenes/refresh` with `{"target":"group:3"}`.
- `POST /api/scenes` with `{"target":"group:3","command":"scene_recall","value":2}`.

This adds Zigbee scenes and MQTT/UI management. It does not expose scenes to
Matter controllers or change existing zauto rules automatically.
