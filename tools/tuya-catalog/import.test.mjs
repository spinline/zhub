import assert from "node:assert/strict";
import { test } from "node:test";
import { convertTuyaDefinition, importProfiles, inventory, ts } from "./import.mjs";

const fixture = `
const supported = {
  fingerprint: tuya.fingerprint("TS0601", ["_TZE_example"]),
  model: "Fallback name",
  description: "Test sensor",
  extend: [tuya.modernExtend.tuyaBase({dp: true, timeStart: "1970", queryOnDeviceAnnounce: true})],
  exposes: [e.temperature(), tuya.exposes.temperatureUnit()],
  meta: {tuyaDatapoints: [[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]]},
  whiteLabel: [tuya.whitelabel("Tuya", "Matched model", "Sensor", ["_TZE_example"])],
};
`;
const empty = { version: 1, profiles: [] };

test("accepts literal definition metadata while keeping datapoint routing fingerprint-specific", () => {
  const source = fixture.replace("  description", '  zigbeeModel: ["old_alias"],\n  version: "0.0.1",\n  description');
  assert.deepEqual(importProfiles(source, empty, ["_TZE_example"]), importProfiles(fixture, empty, ["_TZE_example"]));
  const parse = text => ts.createSourceFile("device.ts", text, ts.ScriptTarget.Latest, true)
    .statements[0].declarationList.declarations[0].initializer;
  assert.throws(() => convertTuyaDefinition(parse(source), undefined, "old_alias"), /requires an exact fingerprint/);
  assert.throws(() => convertTuyaDefinition(parse(source.replace('"0.0.1"', "currentVersion")), "_TZE_example", "TS0601"),
    /dynamic Tuya definition version/);
});

test("specializes an announce predicate for each exact manufacturer", () => {
  const source=fixture.replace('["_TZE_example"]','["_TZE_example", "_TZE_no_query"]')
    .replace("queryOnDeviceAnnounce: true",
      'queryOnDeviceAnnounce: (device) => device.manufacturerName !== "_TZE_no_query"');
  const {profiles}=importProfiles(source,empty,["_TZE_example","_TZE_no_query"]);
  assert.equal(profiles[0].query_on_announce,true);
  assert.equal(profiles[1].query_on_announce,undefined);
  assert.throws(()=>importProfiles(source.replace("device.manufacturerName","device.softwareBuildID"),
    empty,["_TZE_no_query"]),/unsupported Tuya announce predicate/);
});

test("imports only the requested fingerprint and preserves the base catalog", () => {
  const base = { version: 1, profiles: [{ model: "TS0601", manufacturer: "_TZE_other" }] };
  const result = importProfiles(fixture, base, ["_TZE_example"]);
  assert.equal(result.profiles.length, 2);
  assert.deepEqual(result.profiles[0], base.profiles[0]);
  const profile = result.profiles[1];
  assert.equal(profile.name, "Matched model");
  assert.equal(profile.tuya_time_since_2000, false);
  assert.equal(profile.query_on_announce, true);
  assert.equal(profile.features[0].kind.divisor, 10);
  assert.equal(profile.features[1].writable, true);
  assert.equal(profile.features[1].kind.wire, "enum");
});

test("rejects custom converters and setup without producing a partial catalog", () => {
  assert.throws(() => importProfiles(fixture.replace("tuya.valueConverter.divideBy10", "custom.read"), empty, ["_TZE_example"]),
    /unsupported conversion custom.read/);
  assert.throws(() => importProfiles(fixture.replace("dp: true", "dp: true, forceTimeUpdates: true"), empty, ["_TZE_example"]),
    /unsupported Tuya setup option forceTimeUpdates/);
  assert.throws(() => importProfiles(fixture.replace("  description", "  configure() {},\n  description"), empty, ["_TZE_example"]),
    /unsupported or duplicate definition field configure/);
});

test("fails on unknown fingerprints and avoids overwriting an existing profile", () => {
  assert.throws(() => importProfiles(fixture, empty, ["_TZE_missing"]), /expected one literal fingerprint, found 0/);
  const base = importProfiles(fixture, empty, ["_TZE_example"]);
  assert.throws(() => importProfiles(fixture, base, ["_TZE_example"]), /would overwrite an existing profile/);
});

test("inventory distinguishes existing, importable and blocked definitions", () => {
  const blocked = fixture.replaceAll("_TZE_example", "_TZE_blocked")
    .replace("tuya.valueConverter.divideBy10", "custom.read");
  const valid = fixture.replaceAll("_TZE_example", "_TZE_valid");
  const other = 'const other = {model: "XYZ", zigbeeModel: ["XYZ"]};';
  const base = importProfiles(fixture, empty, ["_TZE_example"]);
  const report = inventory([fixture, blocked, valid, other].join("\n"), base);
  assert.deepEqual(report.counts, { existing: 1, importable: 1, review: 1, definitions_without_literal_fingerprint: 1 });
  const rows = Object.fromEntries(report.manufacturers.map((row) => [row.manufacturer, row]));
  assert.equal(rows._TZE_example.status, "existing");
  assert.equal(rows._TZE_blocked.reason, "unsupported conversion custom.read");
  assert.deepEqual(rows._TZE_blocked.recognized_exposes, ["temperature", "temperature_unit"]);
  assert.deepEqual(rows._TZE_valid.features[0], { key: "temperature", dp: 1, writable: false });
});

test("imports independent relay datapoints only when channels share a physical endpoint", () => {
  const relays = `
    const device = {
      model: "Two relays",
      description: "Test",
      fingerprint: tuya.fingerprint("TS0601", ["_TZE_relays"]),
      extend: [tuya.modernExtend.tuyaBase({dp: true})],
      endpoint: () => ({l1: 1, l2: 1}),
      exposes: [e.switch().withEndpoint("l1").setAccess("state", ea.STATE_SET), tuya.exposes.switch().withEndpoint("l2")],
      meta: {multiEndpoint: true, tuyaDatapoints: [[4, "state_l1", tuya.valueConverter.onOff], [8, "state_l2", tuya.valueConverter.onOff]]},
    }; `;
  const [profile] = importProfiles(relays, empty, ["_TZE_relays"]).profiles;
  assert.equal(profile.tuya_endpoint, 1);
  assert.deepEqual(profile.features.map((feature) => [feature.key, feature.dp, feature.writable]),
    [["state_l1", 4, true], ["state_l2", 8, true]]);
  assert.throws(() => importProfiles(relays.replace("l2: 1", "l2: 2"), empty, ["_TZE_relays"]),
    /relays sharing one Tuya endpoint/);
});

test("reads fixed-length relay generators and hexadecimal datapoints without evaluating TypeScript", () => {
  const generated = [
    'const device = {model: "Generated relays", description: "Test",',
    'fingerprint: tuya.fingerprint("TS0601", ["_TZE_generated"]),',
    'extend: [tuya.modernExtend.tuyaBase({dp: true})],',
    'endpoint: () => ({l1: 1, l2: 1, l3: 1}),',
    'exposes: [...Array.from({length: 2}, (_, i) => tuya.exposes.switch().withEndpoint(`l${i + 1}`))],',
    'meta: {multiEndpoint: true, tuyaDatapoints: [[1, "state_l1", tuya.valueConverter.onOff], [0x65, "state_l2", tuya.valueConverter.onOff]]}};',
  ].join("\n");
  const [profile] = importProfiles(generated, empty, ["_TZE_generated"]).profiles;
  assert.deepEqual(profile.features.map(({key, dp}) => [key, dp]), [["state_l1", 1], ["state_l2", 101]]);
  for (const [invalid, message] of [
    [generated.replace("length: 2", "length: size"), /literal relay count/],
    [generated.replace("i + 1", "i + 2"), /invalid relay channel index/],
    [generated.replace("l3: 1", "l3: 2"), /sharing one Tuya endpoint/],
    [generated.replace("length: 2", "length: 3"), /missing datapoint for state_l3/],
  ]) {
    assert.throws(() => importProfiles(invalid, empty, ["_TZE_generated"]), message);
  }
});

test("imports explicit channel countdowns and keeps power-on settings on their declared wire type", () => {
  const relays = `
    const device = {model: "Timed relays", description: "Test",
      fingerprint: tuya.fingerprint("TS0601", ["_TZE_timed"]),
      extend: [tuya.modernExtend.tuyaBase({dp: true})],
      endpoint: () => ({l1: 1, l2: 1}),
      exposes: [
        ...["l1", "l2"].map((ep) => tuya.exposes.switch().withEndpoint(ep)),
        tuya.exposes.countdown().withEndpoint("l2"),
        e.power_on_behavior().withAccess(ea.STATE_SET),
        ...["l1"].map((ep) => e.power_on_behavior(["off", "on", "previous"]).withAccess(ea.STATE_SET).withEndpoint(ep)),
      ],
      meta: {multiEndpoint: true, tuyaDatapoints: [
        [1, "state_l1", tuya.valueConverter.onOff], [2, "state_l2", tuya.valueConverter.onOff],
        [8, "countdown_l2", tuya.valueConverter.countdown],
        [27, "power_on_behavior", tuya.valueConverter.powerOnBehaviorEnum],
        [14, "power_on_behavior_l1", tuya.valueConverter.powerOnBehavior],
      ]},
    };`;
  const [profile] = importProfiles(relays, empty, ["_TZE_timed"]).profiles;
  const [, , timer, globalPower, channelPower] = profile.features;
  assert.equal(timer.dp, 8);
  assert.deepEqual(timer.kind, {type: "number", unit: "s", divisor: 1, min: 0, max: 43200, step: 1});
  assert.equal(globalPower.kind.wire, "enum");
  assert.equal(channelPower.kind.wire, "number");
  assert.deepEqual(channelPower.kind.options, globalPower.kind.options);
  assert.throws(() => importProfiles(relays.replace('off", "on", "previous', 'off", "on", "memory'), empty, ["_TZE_timed"]),
    /unsupported power-on behavior values/);
});

test("preserves literal numeric settings and the MQTT values of explicit binary controls", () => {
  const radar = `
    const device = {
      fingerprint: tuya.fingerprint("TS0601", ["_TZE_radar"]),
      model: "Radar",
      description: "Radar",
      extend: [tuya.modernExtend.tuyaBase({dp: true})],
      exposes: [
        e.presence(),
        e.numeric("range", ea.STATE_SET).withValueMin(0.75).withValueMax(9).withValueStep(0.75).withUnit("m"),
        e.binary("state", ea.STATE_SET, "ON", "OFF").withDescription("Function"),
      ],
      meta: {tuyaDatapoints: [
        [1, "presence", tuya.valueConverter.trueFalse1],
        [4, "range", tuya.valueConverter.divideBy100],
        [104, "state", tuya.valueConverter.onOff],
      ]},
    }; `;
  const [profile] = importProfiles(radar, empty, ["_TZE_radar"]).profiles;
  const [presence, range, state] = profile.features;
  assert.equal(profile.card, "sensor");
  assert.deepEqual(presence.kind, { type: "binary", wire: "number", on: 1, off: 0 });
  assert.equal(presence.writable, undefined);
  assert.deepEqual(range.kind, { type: "number", unit: "m", divisor: 100, min: 0.75, max: 9, step: 0.75 });
  assert.equal(state.place, "config");
  assert.equal(state.mqtt_on_off, true);
  assert.equal(state.description, "Function");
  assert.throws(() => importProfiles(radar.replace('.withValueMax(9)', '.withValueMax(dynamic)'), empty, ["_TZE_radar"]),
    /unsupported numeric option withValueMax/);
  assert.throws(() => importProfiles(radar.replace('.withValueMax(9)', ''), empty, ["_TZE_radar"]),
    /missing or invalid numeric bounds/);
  assert.throws(() => importProfiles(radar.replace('"ON", "OFF"', '"YES", "NO"'), empty, ["_TZE_radar"]),
    /unsupported binary expose/);
});

test("preserves literal, sparse Tuya enum wire values and rejects mixed encodings", () => {
  const input = fixture
    .replace("tuya.exposes.temperatureUnit()", 'e.enum("temperature_unit", ea.STATE_SET, ["celsius", "fahrenheit"])')
    .replace("tuya.valueConverter.temperatureUnitEnum",
      "tuya.valueConverterBasic.lookup({celsius: tuya.enum(7), fahrenheit: tuya.enum(99)})");
  const profile = importProfiles(input, empty, ["_TZE_example"]).profiles[0];
  assert.deepEqual(profile.features[1].kind, {
    type: "enum", wire: "enum", options: [{raw:7,value:"celsius"},{raw:99,value:"fahrenheit"}],
  });
  assert.throws(() => importProfiles(input.replace("tuya.enum(99)", "99"), empty, ["_TZE_example"]), /mixed lookup wire types/);
});

test("imports read-only Tuya motion flags and signed accelerometer metadata", () => {
  const source=fixture.replace("e.temperature(), tuya.exposes.temperatureUnit()", `
    e.vibration(),
    e.tilt(),
    e.numeric("x", ea.STATE).withLabel("Accel. X Component").withValueMin(-128).withValueMax(127).withValueStep(1)
  `).replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
    '[1, "vibration", tuya.valueConverter.trueFalseEnum1], [7, "tilt", tuya.valueConverter.trueFalseEnum1], [101, "x", tuya.valueConverter.twosComplement8Bit]');
  const {profiles:[{features}]}=importProfiles(source,empty,["_TZE_example"]);
  const [vibration,tilt,x]=features;
  assert.deepEqual([vibration.key,tilt.key,x.key],["vibration","tilt","x"]);
  assert.deepEqual([vibration.dp,tilt.dp,x.dp],[1,7,101]);
  assert.deepEqual([vibration.kind,tilt.kind],Array(2).fill({type:"binary",wire:"enum",on:1,off:0}));
  assert.equal(vibration.description,"Indicates whether the device detected vibration");
  assert.equal(x.label,"Accel. X Component");
  assert.equal(x.writable,undefined);
  assert.deepEqual(x.kind,{type:"transform",unit:"",min:-128,max:127,step:1,
    operations:[{op:"signed",width:8},{op:"scale",multiply:1,divide:1,offset:0}]});
});
