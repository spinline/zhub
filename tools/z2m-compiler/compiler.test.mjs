import { test } from "node:test";
import assert from "node:assert/strict";
import { catalogChanges, compile } from "./compiler.mjs";
import { pack, hashFingerprint } from "./pack.mjs";

const definitions = text => [{path: "fixture.ts", text}];
const standard = `import * as m from "./modernExtend";
const definitions = [
  {zigbeeModel: ["TEMP"], model: "T", vendor: "Vendor", description: "Temperature", extend: [m.temperature()]},
  {fingerprint: [{modelID:"TEMP",manufacturerName:"other"}], model: "Other", vendor: "Vendor", description: "Humidity", extend: [m.humidity({reporting: {min: 5,max: 9,change: 10}})]},
  {zigbeeModel: ["NATIVE"], model: "N", vendor: "Vendor", description: "Special", configure() {}, extend: [m.temperature()]},
  {zigbeeModel: ["PARTIAL"], model: "P", vendor: "Vendor", description: "Other", extend: [m.temperature(),m.light({color:true})]},
];`;

test("keeps exact fingerprints, standard scales and reporting while reporting custom code", () => {
  const {profiles, definitions: rows} = compile(definitions(standard), []);
  assert.equal(profiles.length, 2);
  assert.equal(profiles[0].features[0].kind.divisor, 100);
  assert.deepEqual(profiles[1].features[0].zcl.report, {min: 5,max: 9,change: 10});
  assert.equal(rows[2].status, "Requires native Rust implementation");
  assert.equal(rows[3].status, "Partially supported");
});

test("reports collisions and reserves existing identities", () => {
  assert.equal(compile(definitions(standard), [{model:"TEMP"}]).profiles.length, 1);
  assert.equal(compile([...definitions(standard), ...definitions(standard)], []).profiles.length, 0);
});

test("writes a fixed little-endian disk index and rejects duplicate keys", () => {
  const profile = compile(definitions(standard), []).profiles[0];
  const metadata = {version:"test", source_commit:"a".repeat(40), license:"MIT"};
  const data = pack([profile],metadata);
  assert.equal(data.subarray(0,8).toString(), "ZHUBPC01");
  const index = 16 + data.readUInt32LE(12);
  assert.equal(data.readBigUInt64LE(index), hashFingerprint(profile.model,undefined));
  const dataOffset = Number(data.readBigUInt64LE(index+8));
  assert.equal(JSON.parse(data.subarray(dataOffset)).model,profile.model);
  assert.throws(() => pack([profile,profile],metadata), /duplicate/);
});

test("reports only added, changed and removed release profiles", () => {
  const profile = (model, name = model) => ({model, manufacturer: undefined, name});
  const old = [profile("same"), profile("change"), profile("remove")];
  const next = [{...profile("same"), manufacturer: undefined}, profile("change", "revised"), profile("add")];
  assert.deepEqual(catalogChanges(next, JSON.parse(JSON.stringify(old))), {
    added: [profile("add")], changed: [profile("change", "revised")], removed: [profile("remove")],
  });
});

test("withholds a model fallback when an exact hardware variant requires native code", () => {
  const sources = definitions(`import {onOff as relay, identify} from "./modernExtend";
  const definitions = [
    {zigbeeModel:["SHARED"], model:"Shared", vendor:"A", description:"Switch", extend:[relay()]},
    {fingerprint:[{modelID:"SHARED",manufacturerName:"special"}], model:"Variant", vendor:"A",
      description:"Custom switch", configure() {}, extend:[relay()]},
    {fingerprint:[{modelID:"SHARED",manufacturerName:"ordinary"}], model:"Safe", vendor:"A",
      description:"Ordinary switch", extend:[relay({powerOnBehavior:false}), identify()]},
  ];`);
  const result = compile(sources, []);
  assert.equal(result.definitionCount, 3);
  assert.equal(result.profiles.length, 1);
  assert.equal(result.profiles[0].manufacturer, "ordinary");
  assert.equal(result.profiles[0].card, "outlet");
  assert.equal(result.profiles[0].extends[1].type, "identify");
  assert.equal(result.profiles[0].extends[0].type, "on_off");
  assert.match(result.definitions[0].reason, /fallback withheld/);
});

test("combines literal light option spreads without guessing RGB behavior", () => {
  const inputs = definitions(`
    import {light as white} from "./modernExtend";
    const definitions = [
      {zigbeeModel:["WHITE"], model:"White", vendor:"Test", description:"White light",
        extend:[...[white({...{brightness:true}, turnsOffAtBrightness1:true, colorTemp:{range:[153,500]}})]]},
      {zigbeeModel:["RGB"], model:"RGB", vendor:"Test", description:"RGB light",
        extend:[white({color:{modes:["xy"]}})]},
    ];
  `);
  const result = compile(inputs, []);
  assert.equal(result.profiles.length, 1);
  assert.equal(result.profiles[0].extends[0].minimum_brightness, 2);
  assert.equal(result.profiles[0].extends[0].effect, true);
  assert.equal(result.profiles[0].extends[0].color_temp.startup, true);
  assert.match(result.definitions[1].reason, /unsupported light option/);
});

test("resolves nested static helpers and constants while rejecting dynamic mutation", () => {
  const source = `
    import * as m from "./modernExtend";
    const MIN = 150 + 3;
    const option = min => ({colorTemp: {range: [min, 500]}});
    const make = n => [...[m.light({...option(n), powerOnBehavior:false})]];
    const definitions = [
      {model:"test",vendor:"Test",description:"test",zigbeeModel:["STATIC"],extend:make(MIN)},
    ];
  `;
  const result = compile(definitions(source), []);
  assert.equal(result.profiles.length, 1);
  assert.deepEqual(result.profiles[0].extends[0].color_temp, {min:153,max:500,startup:true,report:undefined});
  const dynamic = source.replace("extend:make(MIN)", "extend:make(process.env.LIMIT)");
  assert.equal(compile(definitions(dynamic), []).profiles.length, 0);
  const mutated = source.replace("const MIN = 150 + 3;", "const OPT = {brightness:true}; OPT.brightness = false; const MIN = 153;")
    .replace("...option(n),", "...option(n), ...OPT,");
  assert.equal(compile(definitions(mutated), []).profiles.length, 0);
  const cyclic = source.replace("150 + 3", "MIN");
  assert.equal(compile(definitions(cyclic), []).profiles.length, 0);
});
