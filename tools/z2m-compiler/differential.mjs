import { execFileSync } from "node:child_process";
import { mkdtempSync, copyFileSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import assert from "node:assert/strict";

const require = createRequire(new URL("./reference/package.json", import.meta.url));
const reference = require("zigbee-herdsman-converters");
const { Zcl } = require("zigbee-herdsman");
const tuya = require("zigbee-herdsman-converters/lib/tuya");
const transformModel = "ZHUB-DIFF-TUYA";
const transformVendor = "ZHUB-DIFF";
const transformProfile = {
  model: transformModel, manufacturer: transformVendor, vendor: "Test", card:"sensor", description:"Signed Tuya fixture",
  features:[{key:"temperature",label:"Temperature",place:"card",dp:1,
    kind:{type:"transform",unit:"°C",operations:[{op:"signed",width:8},{op:"scale",multiply:1,divide:10,offset:0}]}}],
};
const [packagePath, reportPath] = process.argv.slice(2);
if (!packagePath) throw new Error("Usage: differential.mjs <catalog.zpc> [report.json]");

const fixtures = [];
function attribute(model, cluster, attr, type, values, manufacturer) {
  for (const value of values) {
    const wire = Buffer.alloc(type === 0x21 || type === 0x29 ? 8 : 7);
    wire.set([0x18, 1, 0x0a]);
    wire.writeUInt16LE(attr, 3);
    wire[5] = type;
    if (type === 0x29) wire.writeInt16LE(value, 6);
    else if (type === 0x21) wire.writeUInt16LE(value, 6);
    else wire[6] = value;
    fixtures.push({ name: `${model}/${cluster}/${attr}/${value}`, model, manufacturer, cluster, data: [...wire] });
  }
}

function datapoint(model, manufacturer, dp, wireType, values) {
  for (const value of values) {
    const payload = Buffer.alloc(wireType === 2 ? 4 : 1);
    if (wireType === 2) payload.writeInt32BE(value);
    else payload[0] = value;
    const prefix = [0x19, 1, 1, 0, 1, dp, wireType, 0, payload.length];
    fixtures.push({ name: `${manufacturer}/dp${dp}/${value}`, model, manufacturer,
      cluster: 0xef00, data: [...prefix, ...payload] });
  }
}

attribute("TH03", 0x0402, 0, 0x29, [2153, -725, 0, 3250]);
attribute("TH03", 0x0405, 0, 0x21, [5532, 0, 10000]);
attribute("TH03", 0x0001, 0x21, 0x20, [0, 1, 97, 198, 200, 255]);
attribute("EFEKTA_THP_LR", 0x0402, 0, 0x29, [-450, 2155]);
attribute("EFEKTA_THP_LR", 0x0403, 0, 0x29, [975, 1013]);
attribute("EFEKTA_THP_LR", 0x0001, 0x20, 0x20, [28, 31, 255]);
attribute("EFEKTA_PWS", 0x0001, 0x0201, 0x21, [1, 60, 240]);
attribute("SNZB-02_EFEKTA", 0x0402, 0x0220, 0x10, [0, 1]);
attribute("SNZB-02_EFEKTA", 0x0402, 0x0221, 0x29, [-40, 22, 90]);
attribute("OCP305", 0x0406, 0, 0x18, [0, 1, 2, 3, 0xff]);
attribute("ZBT-CCTLight-A0001", 0x0006, 0, 0x10, [0, 1]);
attribute("ZBT-CCTLight-A0001", 0x0008, 0, 0x20, [0, 1, 127, 254]);
attribute("ZBT-CCTLight-A0001", 0x0300, 7, 0x21, [153, 250, 500]);
datapoint("TS0601", "_TZE204_s139roas", 9, 4, [0, 1]);
datapoint("Excellux", "EZ500FL", 5, 2, [0, 215, -125]);
datapoint("Excellux", "EZ500FL", 118, 2, [0, 500, 1000]);

datapoint(transformModel, transformVendor, 1, 2, [0, 1, 127, 128, 246, 255, -125]);

for (const [index, fixture] of fixtures.entries()) {
  fixture.data[1] = index + 1;
}
reference.setLogger({debug() {}, info() {}, warning() {}, error() {}});

async function runReference(fixture) {
  reference.clearGlobalStore();
  const endpoint = { ID: 1, inputClusters: [fixture.cluster], outputClusters: [],
    getClusterAttributeValue() {}, getDevice: () => device };
  const device = { ieeeAddr: "0x00124b0000000001", modelID: fixture.model,
    manufacturerName: fixture.manufacturer, type: "Router", endpoints: [endpoint],
    getEndpoint: () => endpoint };
  const mapped = fixture.model === transformModel ? reference.prepareDefinition({
    model: transformModel, vendor: "Test", description: "Signed Tuya fixture",
    extend: [tuya.modernExtend.tuyaBase({dp:true})],
    meta: {tuyaDatapoints: [[1, "temperature", tuya.valueConverterBasic.twosComplementWithBitsizeScaled(8, 10)]]},
  }) : await reference.findByDevice(device);
  if (!mapped) throw new Error(`No Zigbee2MQTT definition for ${fixture.name}`);
  const wire = Buffer.from(fixture.data);
  const frame = Zcl.Frame.fromBuffer(fixture.cluster, Zcl.Header.fromBuffer(wire), wire, {});
  const type = frame.command.name === "report" ? "attributeReport" : "commandDataResponse";
  const data = type === "attributeReport" ? Object.fromEntries(frame.payload.map(item =>
    [Object.values(frame.cluster.attributes).find(attr => attr.ID === item.attrId)?.name ?? item.attrId, item.attrData])) : frame.payload;
  const msg = { device, endpoint, type, data, groupID: 0, cluster: frame.cluster.name,
    meta: { zclTransactionSequenceNumber: frame.header.transactionSequenceNumber, rawData: wire } };
  const state = {};
  const converters = mapped.fromZigbee.filter(item => item.cluster === msg.cluster && item.type.includes(type));
  if (!converters.length) throw new Error(`No converter for ${fixture.name}`);
  for (const converter of converters) {
    Object.assign(state, await converter.convert(mapped, msg,
      value => Object.assign(state, value), {}, { device, state: {}, mapped }));
  }
  return state;
}

const work = mkdtempSync(join(tmpdir(), "zhub-z2m-reference-"));
try {
  copyFileSync(resolve(packagePath), join(work, "device-catalog.zpc"));
  writeFileSync(join(work, "fixtures.json"), JSON.stringify(fixtures));
  writeFileSync(join(work, "device-profiles.json"), JSON.stringify({version:1,profiles:[transformProfile]}));
  execFileSync("cargo", ["+nightly-2026-10-16", "test", "--locked", "--bin", "zhub",
    "hub::tests::catalog_differential_fixtures", "--", "--ignored", "--exact"], {
    env: { ...process.env, ZHUB_DIFFERENTIAL_DIR: work }, stdio: "inherit",
  });
  const native = JSON.parse(readFileSync(join(work, "results.json"), "utf8"));
  const comparisons = [];
  for (const [index, fixture] of fixtures.entries()) {
    const expected = await runReference(fixture);
    const actual = native[index];
    // The MQTT message also keeps Zhub's native keys alongside Z2M aliases.
    if (Object.hasOwn(actual, "state")) delete actual.on;
    if (Object.hasOwn(actual, "brightness")) delete actual.level;
    let matched;
    try { assert.deepEqual(actual, expected); matched = true; }
    catch { matched = false; }
    comparisons.push({ ...fixture, expected, actual, matched });
  }
  if (reportPath) writeFileSync(reportPath, JSON.stringify(comparisons, null, 2) + "\n");
  const failures = comparisons.filter(row => !row.matched);
  for (const row of failures) console.error(row.name, {zigbee2mqtt: row.expected, zhub: row.actual});
  console.log(`${comparisons.length - failures.length}/${comparisons.length} Zigbee frames produced identical state`);
  if (failures.length) process.exitCode = 1;
} finally {
  rmSync(work, {recursive:true, force:true});
}
