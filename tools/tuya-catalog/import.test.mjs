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

test("keeps numeric presets and converts bidirectional fixed divisors", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()",
      'e.numeric("interval", ea.STATE_SET).withValueMin(0).withValueMax(3600).withPreset("initial", 30, "Default value").withPreset("fast", 5, "Fast mode")')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1,"interval",tuya.valueConverterBasic.divideBy(1)]');
  const parsed = ts.createSourceFile("device.ts", source, ts.ScriptTarget.Latest, true);
  const profile = convertTuyaDefinition(parsed.statements[0].declarationList.declarations[0].initializer,
    "_TZE_example", "TS0601", {generated:true});
  assert.equal(profile.features[0].kind.divisor, 1);
  assert.equal(profile.features[0].kind.step, undefined);
  assert.deepEqual(profile.features[0].presets, [
    {name:"initial",value:30,description:"Default value"}, {name:"fast",value:5,description:"Fast mode"},
  ]);
  assert.throws(()=>importProfiles(source.replace('"fast", 5','"initial", 5'), empty, ["_TZE_example"]), /invalid presets/);
  assert.throws(()=>importProfiles(source.replace('"fast", 5','"fast", 4000'), empty, ["_TZE_example"]), /invalid presets/);
  assert.throws(()=>importProfiles(source.replace('"fast", 5','"fast", limit'), empty, ["_TZE_example"]), /unsupported numeric preset/);
});

test("compiles only complete literal ON/OFF mappings as strict binary lookups", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()", 'e.binary("quiet", ea.STATE_SET, "ON", "OFF")')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1,"quiet",tuya.valueConverterBasic.lookup({ON:tuya.enum(2),OFF:tuya.enum(1)})]');
  const [{features:[feature]}] = importProfiles(source,empty,["_TZE_example"]).profiles;
  assert.equal(feature.mqtt_on_off,true);
  assert.deepEqual(feature.kind,{type:"binary",wire:"enum",on:2,off:1,strict:true});
  assert.throws(()=>importProfiles(source.replace("OFF:tuya.enum(1)", "OFF:tuya.enum(2)"),empty,["_TZE_example"]),/lookup does not match/);
  assert.throws(()=>importProfiles(source.replace("OFF:tuya.enum(1)", "OFF:1"),empty,["_TZE_example"]),/mixed lookup wire types/);
});

test("marks explicitly report-only switch state and preserves the saved-state setting", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()",
      'e.switch().setAccess("state", ea.STATE_SET), e.power_on_behavior().withAccess(ea.STATE_SET)')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1,"state",tuya.valueConverter.onOff], [9,"power_on_behavior",tuya.valueConverter.powerOnBehaviorEnum]');
  const [profile] = importProfiles(source,empty,["_TZE_example"]).profiles;
  assert.equal(profile.tuya_state_report_only,true);
  assert.deepEqual(profile.features.map(({key,writable})=>[key,writable]),[["on",true],["power_on_behavior",true]]);
  const [withoutOverride] = importProfiles(source.replace('e.switch().setAccess("state", ea.STATE_SET)', 'e.switch()'),
    empty,["_TZE_example"]).profiles;
  assert.equal(withoutOverride.tuya_state_report_only,undefined);
  const [helper] = importProfiles(source.replace('e.switch().setAccess("state", ea.STATE_SET)', 'tuya.exposes.switch()'),
    empty,["_TZE_example"]).profiles;
  assert.deepEqual(helper, profile);
  assert.throws(()=>importProfiles(source.replace('"state", ea.STATE_SET','"state", ea.STATE'),empty,["_TZE_example"]),/unsupported switch access/);
});

test("preserves soil offset and moisture alarm bounds", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()", 'tuya.exposes.soilCalibration(), tuya.exposes.soilWarning()')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1,"soil_calibration",tuya.valueConverter.raw], [9,"soil_warning",tuya.valueConverter.raw]');
  const [{features}] = importProfiles(source,empty,["_TZE_example"]).profiles;
  assert.deepEqual(features.map(({kind,writable})=>[kind.min,kind.max,kind.step,kind.unit,writable]),
    [[-30,30,1,"%",true],[0,100,1,"%",true]]);
});

test("preserves phase-specific measurement keys and independent Tuya datapoint scales", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()",
      'tuya.exposes.voltageWithPhase("a"), tuya.exposes.currentWithPhase("l2"), e.power_factor().withUnit("%")')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1, "voltage_a", tuya.valueConverter.divideBy10], [9, "current_l2", tuya.valueConverter.divideBy1000], [11, "power_factor", tuya.valueConverter.raw]');
  const [{features}] = importProfiles(source, empty, ["_TZE_example"]).profiles;
  assert.deepEqual(features.map(({key,dp,kind,writable})=>[key,dp,kind.unit,kind.divisor,writable]), [
    ["voltage_a",1,"V",10,undefined], ["current_l2",9,"A",1000,undefined], ["power_factor",11,"%",1,undefined],
  ]);
  assert.throws(()=>importProfiles(source.replace('WithPhase("a")','WithPhase(phase)'),empty,["_TZE_example"]),/phase must be a literal/);
  assert.throws(()=>importProfiles(source.replace('WithPhase("a")','WithPhase("unknown")'),empty,["_TZE_example"]),/unsupported phase expose/);
});

test("preserves alarm observations, self-test outcomes, and Boolean alarm commands", () => {
  const source = fixture
    .replace("e.temperature(), tuya.exposes.temperatureUnit()",
      'tuya.exposes.gasValue().withUnit("LEL"), tuya.exposes.selfTest(), tuya.exposes.selfTestResult(), tuya.exposes.silence()')
    .replace('[1, "temperature", tuya.valueConverter.divideBy10], [9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[1, "gas_value", tuya.valueConverter.divideBy10], [8,"self_test",tuya.valueConverter.raw], '+
      '[9,"self_test_result",tuya.valueConverter.selfTestResult], [16,"silence",tuya.valueConverter.raw]');
  const [{features:[gas,selfTest,result,silence]}] = importProfiles(source, empty, ["_TZE_example"]).profiles;
  assert.deepEqual(gas.kind,{type:"number",unit:"LEL",divisor:10});
  assert.equal(gas.writable,undefined);
  assert.equal(result.kind.wire,"number");
  assert.deepEqual(result.kind.options.map(({raw,value})=>[raw,value]),[[0,"checking"],[1,"success"],[2,"failure"],[3,"others"]]);
  for (const command of [selfTest,silence]) {
    assert.equal(command.writable,true);
    assert.deepEqual(command.kind,{type:"binary",wire:"bool",on:1,off:0});
  }
});

test("keeps Boolean raw datapoints distinct from numeric alarm values", () => {
  const source = `const device = {
    fingerprint: tuya.fingerprint("TS0601", ["_TZE_alarm"]),
    model: "Alarm fixture", description: "Alarm fixture", vendor: "Tuya",
    extend: [tuya.modernExtend.tuyaBase({dp: true})],
    exposes: [e.smoke(), e.tamper(), e.numeric("smoke_concentration", ea.STATE).withUnit("ppm")],
    meta: {tuyaDatapoints: [[1,"smoke",tuya.valueConverter.trueFalse0],
      [4,"tamper",tuya.valueConverter.raw], [5,"smoke_concentration",tuya.valueConverter.raw]]},
  };`;
  const [{features}] = importProfiles(source, empty, ["_TZE_alarm"]).profiles;
  assert.deepEqual(features.map(({kind})=>kind), [
    {type:"binary",wire:"number",on:0,off:1},
    {type:"binary",wire:"bool",on:1,off:0},
    {type:"number",unit:"ppm",divisor:1},
  ]);
});

test("legacy environment converter preserves passive datapoints and rejects extra behavior", () => {
  const source = `const device = {
    fingerprint: tuya.fingerprint("TS0601", ["_TZE_sensor"]),
    model: "legacy sensor", description: "Test sensor", vendor: "Tuya",
    fromZigbee: [legacy.fromZigbee.tuya_illuminance_temperature_humidity_sensor],
    toZigbee: [], exposes: [e.temperature(), e.humidity(), e.illuminance(), e.battery()],
  };`;
  const [profile] = importProfiles(source, empty, ["_TZE_sensor"]).profiles;
  assert.equal(profile.legacy_tuya_sensor, true);
  assert.deepEqual(profile.features.map(({key,dp,kind})=>[key,dp,kind.divisor]), [
    ["temperature",8,10],["humidity",9,1],["battery",3,1],["illuminance",7,1],
  ]);
  assert.throws(()=>importProfiles(source.replace("toZigbee: []", "toZigbee: [custom.write]"), empty, ["_TZE_sensor"]),
    /no writers/);
  assert.throws(()=>importProfiles(source.replace("toZigbee: []", "configure: custom.setup, toZigbee: []"), empty, ["_TZE_sensor"]),
    /additional behavior/);
});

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

test("specializes read-only Tuya Exposes without losing their datapoint reports", () => {
  const source = fixture.replace('["_TZE_example"]','["_TZE_example", "_TZE_other"]')
    .replace('exposes: [e.temperature(), tuya.exposes.temperatureUnit()]',
      'exposes: (device) => [e.temperature(), ...(device?.manufacturerName === "_TZE_example" ? [e.illuminance()] : [])]')
    .replace('[9, "temperature_unit", tuya.valueConverter.temperatureUnitEnum]',
      '[9, "illuminance", tuya.valueConverter.raw], [17, null, null]');
  const {profiles}=importProfiles(source,empty,["_TZE_example","_TZE_other"]);
  assert.deepEqual(profiles.map(profile=>profile.features.map(({key,dp,place})=>[key,dp,place])), [
    [["temperature",1,"card"],["illuminance",9,"card"]],
    [["temperature",1,"card"],["illuminance",9,"hidden"]],
  ]);
  assert.throws(()=>importProfiles(source.replace("device?.manufacturerName","device?.softwareBuildID"),
    empty,["_TZE_example"]),/unsupported Tuya expose predicate/);
  assert.throws(()=>importProfiles(source.replace("[17, null, null]","[9, null, null]"),
    empty,["_TZE_example"]),/duplicate ignored datapoint/);
  assert.throws(()=>importProfiles(source.replace("[17, null, null]","[17, null, tuya.valueConverter.phaseVariant1]"),
    empty,["_TZE_example"]),/datapoint name must be a literal string/);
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

test("infers a whole-unit step only for bounded unscaled Tuya settings", () => {
  const source = fixture.replace("e.temperature(),", 'e.numeric("temperature", ea.STATE_SET).withValueMin(10).withValueMax(180).withUnit("°C"),');
  const raw = source.replace("tuya.valueConverter.divideBy10", "tuya.valueConverter.raw");
  const [profile] = importProfiles(raw, empty, ["_TZE_example"]).profiles;
  assert.deepEqual(profile.features[0].kind, {type:"number",unit:"°C",divisor:1,min:10,max:180,step:1});
  assert.throws(() => importProfiles(source, empty, ["_TZE_example"]), /wire step is unknown/);
  assert.throws(() => importProfiles(raw.replace("withValueMin(10)", "withValueMin(10.5)"), empty, ["_TZE_example"]),
    /wire step is unknown/);
});

test("honors literal white-label fingerprints before later helper labels", () => {
  const original='whiteLabel: [tuya.whitelabel("Tuya", "Matched model", "Sensor", ["_TZE_example"])]';
  const source=fixture.replace(original, `whiteLabel: [
    {model:"Wrong model",fingerprint:[{modelID:"TS011F",manufacturerName:"_TZE_example"}]},
    {model:"First matching model",fingerprint:[{manufacturerName:"_TZE_example"}]},
    tuya.whitelabel("Tuya", "Matched model", "Sensor", ["_TZE_example"]),
  ]`);
  const [profile]=importProfiles(source,empty,["_TZE_example"]).profiles;
  assert.equal(profile.name,"First matching model");
});

test("legacy air quality routing follows the fingerprint and rejects unproven PM2.5", () => {
  const source = `const device = {fingerprint:tuya.fingerprint("TS0601",["_TZE_example"]),
    model:"air", vendor:"Tuya", description:"Air sensor", fromZigbee:[legacy.fromZigbee.tuya_air_quality],
    toZigbee:[], exposes:[e.temperature(),e.humidity(),e.co2(),e.voc().withUnit("ppb"),e.formaldehyd().withUnit("µg/m³")]};`;
  const fields=(id,template=source)=>importProfiles(template.replace("_TZE_example",id),empty,[id]).profiles[0].features;
  const mapping=id=>fields(id).map(f=>[f.dp,f.kind.divisor]);
  assert.deepEqual(mapping("_TZE200_8ygsuhe1"),[[18,undefined],[19,10],[2,1],[21,1],[22,1]]);
  assert.deepEqual(mapping("_TZE200_ryfmq5rl"),[[18,undefined],[19,10],[22,1],[21,10],[2,100]]);
  assert.deepEqual(mapping("_TZE200_mja3fuja"),[[18,undefined],[19,10],[22,1],[21,1],[2,1]]);
  const pm=source.replace("]};",",e.pm25().withValueMin(0).withValueMax(999).withValueStep(1)]};");
  assert.deepEqual(fields("_TZE204_dwcarsat",pm).map(f=>f.dp),[18,19,22,21,20,2]);
  assert.throws(()=>fields("_TZE200_blfcpsxz",pm),/unverified/);
  assert.throws(()=>fields("_TZE_example",source.replace("ppb","ppm")),/unverified/);
});

test("legacy relay conversion requires the reviewed binding and write policy", () => {
  const source = `const device = {
    fingerprint: tuya.fingerprint("TS0601", ["_TZE_example"]), model:"relay", vendor:"Tuya", description:"relay",
    exposes:[e.switch().setAccess("state",ea.STATE_SET)],
    fromZigbee:[legacy.fromZigbee.tuya_switch], toZigbee:[legacy.toZigbee.tuya_switch_state],
    configure:async (device, coordinatorEndpoint)=>{
      await tuya.configureMagicPacket(device,coordinatorEndpoint);
      await reporting.bind(device.getEndpoint(1),coordinatorEndpoint,["genOnOff"]);
    }};`;
  const parse = text => importProfiles(text, empty, ["_TZE_example"]).profiles[0];
  assert.equal(parse(source).legacy_tuya_relay, true);
  assert.throws(() => parse(source.replace("getEndpoint(1)", "getEndpoint(2)")));
  assert.throws(() => parse(source.replace("tuya_switch_state", "another_writer")));
  assert.throws(() => parse(source.replace("ea.STATE_SET", "ea.ALL")));
});

test("scene buttons do not create extra relays or silently drop options", () => {
  const source = `const device = {
    fingerprint:tuya.fingerprint("TS0726",["_TZ3002_example"]),model:"combo",vendor:"Tuya",description:"combo",
    fromZigbee:[fzLocal.TS0726_action],exposes:[e.action(["scene_1","scene_2","scene_3"])],
    extend:[tuya.modernExtend.tuyaBase(),tuya.modernExtend.tuyaOnOff({
      switchMode:true,powerOnBehavior2:true,backlightModeOffOn:true,endpoints:["l1","l2"]})],
    endpoint:(device)=>{return {l1:1,l2:2,l3:3};},meta:{multiEndpoint:true},
    configure:async (device, coordinatorEndpoint)=>{
      await tuya.configureMagicPacket(device,coordinatorEndpoint);
      for (const ep of [1,2,3]) {await reporting.bind(device.getEndpoint(ep),coordinatorEndpoint,["genOnOff"]);}
    }};`;
  const parse = text => importProfiles(text,empty,["_TZ3002_example"]).profiles[0];
  const [bank,buttons] = parse(source).extends;
  assert.deepEqual(bank.endpoints,{l1:1,l2:2});
  assert.deepEqual(Object.values(buttons.endpoints),[1,2,3]);
  for (const modified of [source.replace("l3:3","l3:4"),source.replace("scene_2","scene_3"),
      source.replace("switchMode:true","switchMode:true,onOffCountdown:true"),source.replace("[1,2,3]","[1,2]")])
    assert.throws(() => parse(modified));
});

test("scene countdown follows channel routing and excludes inching fingerprints", () => {
  const source = `const device = {
    fingerprint:tuya.fingerprint("TS0726",["_TZ3002_normal","_TZ300A_inching"]),
    model:"timer",vendor:"Tuya",description:"timer",
    fromZigbee:[fzLocal.TS0726_action],exposes:[e.action(["scene_1","scene_2"])],
    extend:[tuya.modernExtend.tuyaBase(),tuya.modernExtend.tuyaOnOff({
      switchMode:true,powerOnBehavior2:true,backlightModeOffOn:true,indicatorModeNoneRelayPos:true,
      onOffCountdown:true,inchingSwitch:(m)=>m==="_TZ300A_inching",endpoints:["l1","l2"]}),
      tuya.clusters.addTuyaCommonPrivateCluster()],
    endpoint:(device)=>({l1:1,l2:2}),meta:{multiEndpoint:true},
    configure:async (device, coordinatorEndpoint)=>{
      await tuya.configureMagicPacket(device,coordinatorEndpoint);
      for (const ep of [1,2]) {await reporting.bind(device.getEndpoint(ep),coordinatorEndpoint,["genOnOff"]);}
    }};`;
  const parse = (text,id="_TZ3002_normal") => importProfiles(text,empty,[id]).profiles[0];
  const profile=parse(source);
  assert.equal(profile.tuya_inching_reports,true);
  assert.equal(profile.extends[0].tuya_countdown,true);
  assert.deepEqual(profile.extends[0].endpoints,{l1:1,l2:2});
  assert.equal(profile.features.find(f=>f.key==="indicator_mode").zcl.attribute,0x8001);
  assert.throws(()=>parse(source,"_TZ300A_inching"));
  assert.throws(()=>parse(source.replace("m===","m!==")));
  assert.throws(()=>parse(source.replace("onOffCountdown:true","onOffCountdown:(m)=>true")));
});

test("Tuya ZCL relays keep per-fingerprint options and ordered channel bindings",()=>{
  const source=`const device={
    fingerprint:tuya.fingerprint("TS0002",["_TZ3000_a","_TZ3000_b","_TZ3000_c"]),
    vendor:"Tuya",model:"dual",description:"Dual switch",
    extend:[tuya.modernExtend.tuyaBase(),tuya.modernExtend.tuyaOnOff({
      endpoints:["l1","l2"],onOffCountdown:true,switchType:true,
      powerOnBehavior2:m=>m==="_TZ3000_a"||m==="_TZ3000_c",
      backlightModeOffOn:m=>m!=="_TZ3000_a",indicatorMode:m=>["_TZ3000_b"].includes(m),
      inchingSwitch:m=>m==="_TZ3000_c"})],
    meta:{multiEndpoint:true},endpoint:(device)=>{return {l1:1,l2:2};},
    configure:async (device,coordinatorEndpoint)=>{
      await tuya.configureMagicPacket(device,coordinatorEndpoint);
      await reporting.bind(device.getEndpoint(1),coordinatorEndpoint,["genOnOff"]);
      await reporting.bind(device.getEndpoint(2),coordinatorEndpoint,["genOnOff"]);
    }};`;
  const parse=(text,id="a")=>importProfiles(text,empty,["_TZ3000_"+id]).profiles[0];
  const a=parse(source);
  assert.equal(a.tuya_switch_channels,2);
  assert.equal(a.tuya_inching_reports,undefined);
  const registered=source.replace("})],","}),tuya.clusters.addTuyaCommonPrivateCluster()],")
    .replace('["_TZ3000_b"].includes(m)','!["_TZ3000_a"].includes(m)');
  assert.equal(parse(registered).tuya_inching_reports,true);
  assert.throws(()=>parse(registered,"c"));
  const reporting=registered.replace(/await reporting.bind[\s\S]*?;\s*await reporting.bind[^;]+;/,
    'for (const endpoint of [device.getEndpoint(1),device.getEndpoint(2)]) {await reporting.bind(endpoint,coordinatorEndpoint,["genOnOff"]);await reporting.onOff(endpoint);}');
  assert.deepEqual(parse(reporting).extends[0].report,{min:0,max:3600,change:0});
  assert.throws(()=>parse(reporting.replace("reporting.onOff(endpoint)","reporting.onOff(device.getEndpoint(1))")));
  assert.deepEqual(a.features.map(f=>[f.key,f.zcl.endpoint]),[["switch_type",1],["power_on_behavior_l1",1],["power_on_behavior_l2",2]]);
  assert.deepEqual(parse(source,"b").features.map(f=>f.key),["switch_type","indicator_mode","backlight_mode"]);
  assert.throws(()=>parse(source,"c"));
  for(const change of [["l2:2","l2:3"],["getEndpoint(2)","getEndpoint(1)"],["||m===","||unknown(m)||m==="],
      ["powerOnBehavior2","powerOnBehavior3"],["onOffCountdown:true","onOffCountdown:m=>m!==\"other\""]])
    assert.throws(()=>parse(source.replace(...change)));
});
