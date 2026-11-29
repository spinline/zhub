import { execFileSync } from "node:child_process";
import { mkdtempSync, copyFileSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createRequire } from "node:module";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import assert from "node:assert/strict";

const [packagePath, reportPath, upstreamPath] = process.argv.slice(2);
if (!packagePath || !reportPath || !upstreamPath)
  throw new Error("Usage: differential.mjs <catalog.zpc> <report.json> <built upstream checkout>");
const upstream = resolve(upstreamPath);
const require = createRequire(join(upstream, "package.json"));
const reference = require(join(upstream, "dist/index.js"));
const { Zcl } = require("zigbee-herdsman");
const tuya = require(join(upstream, "dist/lib/tuya.js"));
const modern = require(join(upstream, "dist/lib/modernExtend.js"));
const transformModel = "ZHUB-DIFF-TUYA";
const transformVendor = "ZHUB-DIFF";
const transformProfile = {
  model: transformModel, manufacturer: transformVendor, vendor: "Test", card:"sensor", description:"Signed Tuya fixture",
  features:[{key:"temperature",label:"Temperature",place:"config",dp:1,writable:true,
    kind:{type:"transform",unit:"°C",min:-12.8,max:12.7,
      operations:[{op:"signed",width:8},{op:"scale",multiply:1,divide:10,offset:0}],
      encode:[{op:"inverse_scale",multiply:1,divide:10,offset:0},{op:"round",mode:"nearest"},{op:"signed_bits",width:8}]}}],
};
const catalog = readFileSync(packagePath);
if (catalog.subarray(0,8).toString() !== "ZHUBPC01") throw new Error("Invalid ZPC signature");
const metadata = JSON.parse(catalog.subarray(16,16+catalog.readUInt32LE(12)).toString());
const git = ["-C",upstream];
const revision = execFileSync("git",[...git,"rev-parse","HEAD"],{encoding:"utf8"}).trim();
const dirty = execFileSync("git",[...git,"status","--porcelain","--untracked-files=no"],{encoding:"utf8"}).trim();
const built = JSON.parse(readFileSync(join(upstream,"dist/zhub-reference.json"),"utf8"));
if (revision !== metadata.source_commit || dirty || built.commit !== revision)
  throw new Error("Zigbee2MQTT reference and catalog must use the same clean upstream commit");
const provenance = {
  commit: revision,
  converter: require("./package.json").version,
  herdsman: require("zigbee-herdsman/package.json").version,
};
if (built.converter !== provenance.converter || built.herdsman !== provenance.herdsman)
  throw new Error("Zigbee2MQTT reference dependencies changed after the build");

const fixtures = [];
function attribute(model, cluster, attr, type, values, manufacturer, extra={}) {
  for (const value of values) {
    const wire = Buffer.alloc([0x19,0x21,0x29].includes(type) ? 8 : 7);
    wire.set([0x18, 1, 0x0a]);
    wire.writeUInt16LE(attr, 3);
    wire[5] = type;
    if (type === 0x29) wire.writeInt16LE(value, 6);
    else if (type === 0x21 || type === 0x19) wire.writeUInt16LE(value, 6);
    else wire[6] = value;
    fixtures.push({ name: `${model}/${cluster}/${attr}/${value}`, model, manufacturer, cluster, data: [...wire], ...extra });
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
attribute("ZB-DoorSensor-D0007", 0x0500, 2, 0x19, [0,1,4,8,13]);
attribute("OCP305", 0x0406, 0, 0x18, [0, 1, 2, 3, 0xff]);
attribute("ZBT-CCTLight-A0001", 0x0006, 0, 0x10, [0, 1]);
attribute("ZBT-CCTLight-A0001", 0x0008, 0, 0x20, [0, 1, 127, 254]);
attribute("ZBT-CCTLight-A0001", 0x0300, 7, 0x21, [153, 250, 500]);
datapoint("TS0601", "_TZE204_s139roas", 9, 4, [0, 1]);
datapoint("Excellux", "EZ500FL", 5, 2, [0, 215, -125]);
datapoint("Excellux", "EZ500FL", 118, 2, [0, 500, 1000]);

datapoint(transformModel, transformVendor, 1, 2, [0, 1, 127, 128, 246, 255, -125]);

const meterModel = "ZHUB-DIFF-METER";
const meterProfile = {model:meterModel, vendor:"Test", card:"sensor", description:"Meter fixture",
  extends:[{type:"electricity_meter",measurements:[{quantity:"power",endpoint:11}]}]};
attribute(meterModel,0x0b04,0x0604,0x21,[2],undefined,{endpoint:11,series:"power"});
attribute(meterModel,0x0b04,0x0605,0x21,[100],undefined,{endpoint:11,series:"power"});
attribute(meterModel,0x0b04,0x050b,0x29,[-1250,350],undefined,{endpoint:11,series:"power"});

const endpointModel = "ZHUB-DIFF-ENDPOINT";
const endpointProfile = {model:endpointModel,vendor:"Test",card:"sensor",description:"Endpoint fixture",
  features:[{key:"threshold_remote",label:"Threshold",place:"config",writable:true,
    kind:{type:"number",unit:"",min:1,max:100},
    zcl:{cluster:0x0402,attribute:0x0210,data_type:0x21,endpoint:11}}]};
attribute(endpointModel,0x0402,0x0210,0x21,[35,51],undefined,{endpoint:11});

const entries = JSON.parse(readFileSync(join(dirname(packagePath),"catalog.json"),"utf8")).profiles;
const covered = new Set();
for (const profile of entries) {
  if (covered.size >= 12) break;
  const selected = profile.features?.find(f => f.kind.type === "number" && f.kind.divisor === 100 &&
    !f.zcl?.manufacturer && !f.zcl?.endpoint && f.zcl?.attribute === 0 &&
    ((f.key === "temperature" && f.zcl.cluster === 0x0402 && f.zcl.data_type === 0x29) ||
     (f.key === "humidity" && f.zcl.cluster === 0x0405 && f.zcl.data_type === 0x21)));
  if (!selected || covered.has(profile.vendor) || fixtures.some(f => f.model === profile.model)) continue;
  covered.add(profile.vendor);
  const attr = selected.zcl;
  attribute(profile.model, attr.cluster, attr.attribute, attr.data_type, attr.data_type === 0x29 ?
    [0,-725,2143] : [0,5321,10000], profile.manufacturer, {generated:true,feature:selected.key});
}

const relayVendors = new Set();
const relayFixtures = entries.flatMap(profile => {
  const relay = profile.extends?.find(item=>item.type === "relay_bank");
  if (!relay || relayVendors.has(profile.vendor)) return [];
  const channels = Object.entries(relay.endpoints);
  if (channels.length < 2) return [];
  relayVendors.add(profile.vendor);
  const [name, endpoint] = channels.at(-1);
  return [{model:profile.model,manufacturer:profile.manufacturer,name,endpoint,powerOnBehavior:relay.power_on_behavior}];
}).slice(0,4);
for (const {model, manufacturer, name, endpoint} of relayFixtures)
  attribute(model,0x0006,0,0x10,[0,1],manufacturer,{endpoint,generated:true,feature:`state_${name}`});

for (const profile of entries.filter(p=>p.extends?.some(item=>item.type === "remote_on_off")).slice(0,4)) {
  const remote = profile.extends.find(item=>item.type === "remote_on_off");
  const endpoint = Object.values(remote.endpoints ?? {}).at(-1) ?? 1;
  for (const [command,payload] of [[0,[]],[1,[]],[2,[]],[0x40,[0,0]]]) {
    fixtures.push({name:`${profile.model}/remote/${command}`, model:profile.model,manufacturer:profile.manufacturer,
      cluster:6,endpoint,group:command === 2 ? 18 : undefined,data:[0x01,1,command,...payload],generated:true,feature:"action"});
  }
}

const meterVendors = new Set();
const generatedMeters = entries.filter(profile => {
  if (!profile.extends?.some(item=>item.type === "electricity_meter" &&
    item.measurements.some(m=>m.quantity === "power" && m.scaled_report_change && !m.fixed)) ||
    meterVendors.has(profile.vendor)) return false;
  meterVendors.add(profile.vendor);
  return true;
}).slice(0,4);
const meterFactors = {
  0x0301:1,0x0302:100,0x0400:1,0x0401:10,0x0600:1,0x0601:10,0x0602:1,0x0603:1000,0x0604:2,0x0605:100,
};
for (const {model,manufacturer} of generatedMeters) {
  const extra = {series:`meter:${model}/${manufacturer ?? ""}`,generated:true,feature:"power"};
  attribute(model,0x0b04,0x0604,0x21,[2],manufacturer,extra);
  attribute(model,0x0b04,0x0605,0x21,[100],manufacturer,extra);
  attribute(model,0x0b04,0x050b,0x29,[-1250,350],manufacturer,extra);
}

const seriesAttrs = new Map();
const seriesState = new Map();
const endpointReference = () => reference.prepareDefinition({model:endpointModel,vendor:"Test",description:"Endpoint fixture",
  extend:[modern.deviceEndpoints({endpoints:{other:1,remote:11}}),modern.numeric({
    name:"threshold",description:"Threshold",cluster:"msTemperatureMeasurement",attribute:{ID:0x0210,type:0x21},
    endpointNames:["remote"],valueMin:1,valueMax:100,access:"ALL",
  })]});
for (const [index, fixture] of fixtures.entries()) {
  fixture.data[1] = index + 1;
}
reference.setLogger({debug() {}, info() {}, warning() {}, error() {}});

async function runReference(fixture) {
  reference.clearGlobalStore();
  const attributes = fixture.series ? (seriesAttrs.get(fixture.series) ?? {}) : {};
  const endpoint = { ID: fixture.endpoint ?? 1, inputClusters: [fixture.cluster], outputClusters: [],
    getClusterAttributeValue(cluster,key) {return attributes[key];}, getDevice: () => device };
  const device = { ieeeAddr: "0x00124b0000000001", modelID: fixture.model,
    manufacturerName: fixture.manufacturer, type: "Router", endpoints: [endpoint],
    getEndpoint: () => endpoint };
  const mapped = fixture.model === transformModel ? reference.prepareDefinition({
    model: transformModel, vendor: "Test", description: "Signed Tuya fixture",
    extend: [tuya.modernExtend.tuyaBase({dp:true})],
    meta: {tuyaDatapoints: [[1, "temperature", tuya.valueConverterBasic.twosComplementWithBitsizeScaled(8, 10)]]},
  }) : fixture.model === endpointModel ? endpointReference()
    : fixture.model === meterModel ? reference.prepareDefinition({model:meterModel,vendor:"Test",description:"Meter fixture",
      extend:[modern.electricityMeter({cluster:"electrical",configureReporting:false,voltage:false,current:false})]})
    : await reference.findByDevice(device);
  if (!mapped) throw new Error(`No Zigbee2MQTT definition for ${fixture.name}`);
  const wire = Buffer.from(fixture.data);
  const frame = Zcl.Frame.fromBuffer(fixture.cluster, Zcl.Header.fromBuffer(wire), wire, {});
  const type = frame.command.name === "report" ? "attributeReport" : fixture.cluster === 0xef00 ?
    "commandDataResponse" : `command${frame.command.name[0].toUpperCase()}${frame.command.name.slice(1)}`;
  const data = type === "attributeReport" ? Object.fromEntries(frame.payload.map(item =>
    [Object.values(frame.cluster.attributes).find(attr => attr.ID === item.attrId)?.name ?? item.attrId, item.attrData])) : frame.payload;
  if (fixture.series && type === "attributeReport") {
    Object.assign(attributes, data);
    seriesAttrs.set(fixture.series, attributes);
  }
  const msg = { device, endpoint, type, data, groupID: fixture.group ?? 0, cluster: frame.cluster.name,
    meta: { zclTransactionSequenceNumber: frame.header.transactionSequenceNumber, rawData: wire } };
  const state = fixture.series ? {...seriesState.get(fixture.series)} : {};
  const converters = mapped.fromZigbee.filter(item => item.cluster === msg.cluster && item.type.includes(type));
  if (!converters.length) throw new Error(`No converter for ${fixture.name}`);
  for (const converter of converters) {
    Object.assign(state, await converter.convert(mapped, msg,
      value => Object.assign(state, value), {}, { device, state: {}, mapped }));
  }
  if (fixture.series) seriesState.set(fixture.series, state);
  return state;
}

const privateModel = "ZHUB-DIFF-PRIVATE";
const privateProfile = { model:privateModel,vendor:"Test",card:"sensor",description:"Manufacturer attribute fixture",
  features:[{key:"private_offset",label:"Offset",place:"config",writable:true,
    kind:{type:"number",unit:"°C",min:-100,max:100,divisor:10},
    zcl:{cluster:0x0402,attribute:0x0210,data_type:0x29,manufacturer:0x1234}}] };

const outbound = [];
function commandCases(model, clusters, messages, {manufacturer, light=false, generated=false}={}) {
  for (const message of messages) outbound.push({
    name:`${model}/${JSON.stringify(message)}`, model, manufacturer, clusters, message, light, generated, endpoint:11,
  });
}
commandCases("ZBT-CCTLight-A0001", [6,8,0x0300], [
  {state:"ON"}, {state:"OFF"}, {brightness:125}, {brightness:180,transition:1.2},
  {color_temp:250}, {color_temp:300,transition:2.5}, {state:"ON",brightness:150,color_temp:250,transition:1.5},
], {light:true});
commandCases("ZBT-CCTLight-A0001",[6],[
  {power_on_behavior:"off"}, {power_on_behavior:"on"}, {power_on_behavior:"previous"}, {power_on_behavior:"invalid"},
]);
commandCases("TRVZB",[0x0201],[{occupied_heating_setpoint:21.5},{occupied_heating_setpoint:25}]);
commandCases("TS0601",[0xef00],[{temperature_unit:"celsius"},{temperature_unit:"fahrenheit"},{temperature_unit:"INVALID"}],
  {manufacturer:"_TZE204_s139roas"});
commandCases(transformModel,[0xef00],[{temperature:-12.8},{temperature:0},{temperature:12.7}],{manufacturer:transformVendor});
commandCases(privateModel,[0x0402],[{private_offset:-12.5},{private_offset:1.2},{private_offset:9000}]);
commandCases(endpointModel,[0x0402],[{threshold_remote:1},{threshold_remote:100}]);
const writableProfiles = new Set();
for (const profile of entries) {
  if (writableProfiles.size >= 4) break;
  if (!fixtures.some(f => f.model === profile.model && f.manufacturer === (profile.manufacturer ?? undefined))) continue;
  const feature = profile.features?.find(f => f.writable && f.zcl?.attribute >= 0x100 && !f.zcl.manufacturer &&
    !f.zcl.endpoint && [0x21, 0x29].includes(f.zcl.data_type) && f.kind.type === "number" && f.kind.divisor === 1 &&
    Number.isInteger(f.kind.min) && Number.isInteger(f.kind.max));
  if (!feature || writableProfiles.has(profile.model)) continue;
  writableProfiles.add(profile.model);
  const {min, max} = feature.kind;
  const values = [...new Set([min, Math.trunc((min + max) / 2), max, ...(min <= 0 && max >= 0 ? [0] : [])])];
  commandCases(profile.model, [feature.zcl.cluster], values.map(value => ({[feature.key]:value})),
    {manufacturer:profile.manufacturer ?? undefined, generated:true});
}


for (const {model, manufacturer, name, endpoint, powerOnBehavior} of relayFixtures) {
  for (const [property, values] of [[`state_${name}`,["ON","OFF","TOGGLE"]], ...(powerOnBehavior ? [[`power_on_behavior_${name}`,["previous"]]] : [])]) {
    for (const value of values) outbound.push({
      name:`${model}/${property}/${value}`,model,manufacturer,endpoint,channel:name,clusters:[6],
      message:{[property]:value},light:false,generated:true,
    });
  }
  outbound.push({name:`${model}/timed_${name}`,model,manufacturer,endpoint,channel:name,clusters:[6],
    message:{[`state_${name}`]:"ON",[`on_time_${name}`]:32.3,[`off_wait_time_${name}`]:0.5},light:false,generated:true});
}

for (const {model,manufacturer,extends:extensions} of generatedMeters) {
  const meter = extensions.find(item=>item.type === "electricity_meter");
  for (const cluster of [0x0b04, ...(meter.measurements.some(m=>m.quantity === "energy" && m.report) ? [0x0702] : [])]) {
    outbound.push({name:`${model}/reporting_${cluster.toString(16)}`,model,manufacturer,endpoint:11,
      clusters:[0,6,8,0x0b04,0x0702], message:{},light:false,generated:true,
      reporting:meterFactors,reporting_cluster:cluster});
  }
}

function framesOnly(result) {
  return result.rejected ? {rejected:true,frames:result.frames ?? []} : {frames:result.frames};
}

async function outboundReference(fixture) {
  reference.clearGlobalStore();
  const frames = [];
  function record(endpointId, frameType, clusterKey, command, payload, options={}) {
    const frame = Zcl.Frame.create(frameType, Zcl.Direction.CLIENT_TO_SERVER,
      options.disableDefaultResponse ?? false, options.manufacturerCode, 0, command, clusterKey, payload, {});
    let bytes = frame.toBuffer().subarray(frame.header.length);
    if (frame.cluster.ID === 0xef00) bytes = bytes.subarray(2); // Tuya's independent transaction sequence
    frames.push({endpoint:endpointId,frame_type:frameType,cluster:frame.cluster.ID,command:frame.command.ID,
      manufacturer:frame.header.manufacturerCode ?? null,payload:[...bytes]});
  }
  const attrId = (cluster,key) => /^\d+$/.test(key) ? Number(key) : Zcl.Utils.getCluster(cluster,undefined,{}).attributes[key]?.ID;
  const endpoint = {
    constructor:{name:"Endpoint"}, ID:fixture.endpoint, inputClusters:fixture.clusters, outputClusters:[],
    getDevice:()=>device, supportsInputCluster:key=>fixture.clusters.includes(Zcl.Utils.getCluster(key,undefined,{}).ID),
    supportsOutputCluster:()=>false,
    getInputClusters:()=>fixture.clusters.map(cluster=>Zcl.Utils.getCluster(cluster,undefined,{})),
    saveClusterAttributeKeyValue() {}, save() {},
    getClusterAttributeValue(cluster,key) {
      if (fixture.reporting) return fixture.reporting[attrId(cluster,key)];
      return ({colorTempPhysicalMin:153,colorTempPhysicalMax:500,currentLevel:100,onLevel:255,onOff:1})[key];
    },
    async command(cluster,name,payload,options) { record(this.ID, Zcl.FrameType.SPECIFIC,cluster,name,payload,options); },
    async write(cluster,attributes,options) {
      const payload = Object.entries(attributes).map(([key,attr])=>({
        attrId:attrId(cluster,key),
        dataType:typeof attr === "object" ? attr.type : Zcl.Utils.getCluster(cluster,undefined,{}).attributes[key].type,
        attrData:typeof attr === "object" ? attr.value : attr,
      }));
      record(this.ID, Zcl.FrameType.GLOBAL,cluster,"write",payload,options);
    },
    async bind() {},
    async configureReporting(cluster, fields) {
      const attributes = Zcl.Utils.getCluster(cluster,undefined,{}).attributes;
      record(this.ID, Zcl.FrameType.GLOBAL,cluster,"configReport",fields.map(field=>({
        direction:0,attrId:attrId(cluster,field.attribute),dataType:attributes[field.attribute].type,
        minRepIntval:field.minimumReportInterval,maxRepIntval:field.maximumReportInterval,repChange:field.reportableChange,
      })));
    },
    async read(cluster,attributes,options) {
      if (!fixture.reporting) record(this.ID, Zcl.FrameType.GLOBAL,cluster,"read",attributes.map(key=>({attrId:attrId(cluster,key)})),options);
      return Object.fromEntries(attributes.map(key=>[key,this.getClusterAttributeValue(cluster,key)]));
    },
  };
  const device = { ieeeAddr:"0x00124b0000000001",modelID:fixture.model,manufacturerName:fixture.manufacturer,
    manufacturerID:0, powerSource:"Mains (single phase)", type:"Router",endpoints:[endpoint],getEndpoint:()=>endpoint, save() {} };
  let mapped;
  if (fixture.model === transformModel) {
    mapped = reference.prepareDefinition({model:transformModel,vendor:"Test",description:"Signed fixture",
      extend:[tuya.modernExtend.tuyaBase({dp:true})],
      meta:{tuyaDatapoints:[[1,"temperature",tuya.valueConverterBasic.twosComplementWithBitsizeScaled(8,10)]]}});
  } else if (fixture.model === endpointModel) {
    mapped = endpointReference();
  } else if (fixture.model === privateModel) {
    mapped = reference.prepareDefinition({model:privateModel,vendor:"Test",description:"Private fixture",
      extend:[modern.numeric({name:"private_offset",description:"Offset",cluster:"msTemperatureMeasurement",
        attribute:{ID:0x0210,type:0x29},zigbeeCommandOptions:{manufacturerCode:0x1234},
        scale:10,valueMin:-100,valueMax:100,access:"ALL"})]});
  } else {
    mapped = await reference.findByDevice(device);
  }
  if (!mapped) throw new Error(`Missing outbound Zigbee2MQTT definition: ${fixture.model}`);
  if (fixture.reporting) {
    if (!mapped.configure) throw new Error("Missing Zigbee2MQTT reporting setup");
    await mapped.configure(device,{ID:1},mapped);
    return {frames:frames.filter(frame=>frame.cluster === fixture.reporting_cluster)};
  }
  const alias = key => fixture.model === endpointModel ? key.replace(/_remote$/, "") :
    fixture.channel && key.endsWith(`_${fixture.channel}`) ? key.slice(0,-fixture.channel.length-1) : key;
  const meta = {mapped,device,
    message:Object.fromEntries(Object.entries(fixture.message).map(([key,value])=>[alias(key),value])),
    state:{state:"ON",brightness:100},options:{},endpoint_name:fixture.channel};
  const converters = new Set();
  try {
    for (const [property,value] of Object.entries(fixture.message)) {
      const key = alias(property);
      if (key === "transition") continue;
      const converter = mapped.toZigbee.find(item=>item.convertSet && item.key?.includes(key)) ??
        (fixture.clusters.includes(0xef00) && mapped.toZigbee.find(item=>item.convertSet && !item.key));
      if (!converter) throw new ReferenceError(`No converter for ${key}`);
      if (converters.has(converter)) continue;
      converters.add(converter);
      await converter.convertSet(endpoint,key,value,meta);
    }
    return {frames};
  } catch (error) {
    if (error instanceof ReferenceError) throw error;
    if (frames.length) return {frames,rejected:true,reason:error.message};
    return {rejected:true,reason:error.message};
  }
}

const work = mkdtempSync(join(tmpdir(), "zhub-z2m-reference-"));
try {
  copyFileSync(resolve(packagePath), join(work, "device-catalog.zpc"));
  writeFileSync(join(work, "fixtures.json"), JSON.stringify(fixtures));
  writeFileSync(join(work, "device-profiles.json"), JSON.stringify({version:1,profiles:[transformProfile,privateProfile,meterProfile,endpointProfile]}));
  execFileSync("cargo", ["+nightly-2026-10-16", "test", "--locked", "--bin", "zhub",
    "hub::tests::catalog_differential_fixtures", "--", "--ignored", "--exact"], {
    env: { ...process.env, ZHUB_DIFFERENTIAL_DIR: work }, stdio: "inherit",
  });
  writeFileSync(join(work,"outbound.json"),JSON.stringify(outbound));
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub",
    "hub::tests::catalog_outbound_fixtures","--","--ignored","--exact"],{
    env:{...process.env,ZHUB_DIFFERENTIAL_DIR:work},stdio:"inherit",
  });
  const native = JSON.parse(readFileSync(join(work, "results.json"), "utf8"));
  const comparisons = [];
  for (const [index, fixture] of fixtures.entries()) {
    let expected, error;
    try { expected = await runReference(fixture); }
    catch (failure) { error = failure.message; }
    const actual = native[index];
    // The MQTT message also keeps Zhub's native keys alongside Z2M aliases.
    if (Object.hasOwn(actual, "state")) delete actual.on;
    if (Object.hasOwn(actual, "brightness")) delete actual.level;
    let matched;
    try { assert.deepEqual(actual, expected); matched = true; }
    catch { matched = false; }
    comparisons.push({ ...fixture, expected:expected ?? null, actual, matched, ...(error && {reason:error}),
      ...(!error && !matched && {reason:"Different MQTT payload"}) });
  }
  if (reportPath) writeFileSync(reportPath, JSON.stringify(comparisons, null, 2) + "\n");
  const failures = comparisons.filter(row => !row.matched);
  for (const row of failures) console.error(row.name, {zigbee2mqtt: row.expected, zhub: row.actual});
  console.log(`${comparisons.length - failures.length}/${comparisons.length} Zigbee frames produced identical state`);
  const nativeOutbound = JSON.parse(readFileSync(join(work,"outbound-results.json"),"utf8"));
  const outgoing = [];
  for (const [index, fixture] of outbound.entries()) {
    let expected, matched = true, reason;
    const actual = nativeOutbound[index];
    try {
      expected = await outboundReference(fixture);
      assert.deepEqual(framesOnly(actual),framesOnly(expected));
    } catch (error) {
      matched = false;
      reason = error.message;
    }
    outgoing.push({...fixture,expected:expected ?? null,actual,matched,reason});
    if (!matched) console.error(fixture.name,{reason,zigbee2mqtt:expected,zhub:actual});
  }
  const fingerprint = fixture => JSON.stringify([fixture.model,fixture.manufacturer ?? null]);
  const tested = [...new Map([...comparisons,...outgoing].map(fixture=>[fingerprint(fixture),fixture])).values()];
  const modelCoverage = tested.map(fixture => {
    const identity = fingerprint(fixture);
    const incoming = comparisons.filter(row=>fingerprint(row) === identity);
    const sent = outgoing.filter(row=>fingerprint(row) === identity);
    return {model:fixture.model,manufacturer:fixture.manufacturer,
      inbound:incoming.length,outbound:sent.length,
      inbound_features:[...new Set(incoming.flatMap(row=>Object.keys(row.expected ?? {})))],
      outbound_properties:[...new Set(sent.flatMap(row=>row.reporting ? [`reporting_${row.reporting_cluster.toString(16)}`] : Object.keys(row.message)))],
    };
  });
  const testedKeys = new Set(tested.map(fingerprint));
  const coverage = {provenance, representative:true, generated:{inbound:comparisons.filter(row=>row.generated).length,
    outbound:outgoing.filter(row=>row.generated).length},
    catalog_profiles:entries.length, catalog_profiles_sampled:entries.filter(row=>testedKeys.has(fingerprint(row))).length,
    unverified:"Tests cover selected features and frames only; no radio or hardware validation.",
    inbound:{tests:comparisons.length,passed:comparisons.length-failures.length},
    outbound:{tests:outgoing.length,passed:outgoing.filter(row=>row.matched).length},
    fingerprints:modelCoverage};
  writeFileSync(join(dirname(reportPath),"differential-outbound.json"),JSON.stringify(outgoing,null,2)+"\n");
  writeFileSync(join(dirname(reportPath),"coverage.json"),JSON.stringify(coverage,null,2)+"\n");
  console.log(`${coverage.outbound.passed}/${coverage.outbound.tests} outbound messages matched`);
  if (failures.length || outgoing.some(row=>!row.matched)) process.exitCode = 1;
} finally {
  rmSync(work, {recursive:true, force:true});
}
