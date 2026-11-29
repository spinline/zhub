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
  {zigbeeModel: ["PARTIAL"], model: "P", vendor: "Vendor", description: "Other", extend: [m.temperature(),m.light()]},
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
