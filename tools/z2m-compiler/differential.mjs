import {temperatureFunctionalEvidence} from "./color-contract.mjs";
import { execFileSync } from "node:child_process";
import { mkdtempSync, copyFileSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { createDevice, fingerprint, openReference } from "./reference-context.mjs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";

const [packagePath, reportPath, upstreamPath, auditPath] = process.argv.slice(2);
if (!packagePath || !reportPath || !upstreamPath)
  throw new Error("Usage: differential.mjs <catalog.zpc> <report.json> <built upstream checkout>");
const {upstream, require, reference, Zcl, provenance, readManufacturerCode} = openReference(packagePath,upstreamPath);
const audit = auditPath ? JSON.parse(readFileSync(auditPath,"utf8")) : {inbound:[],outbound:[],custom_clusters:{}};
const customClusters = fixture => fixture.catalogAudit ? audit.custom_clusters[fingerprint(fixture)] ?? {} : {};

// The dense Tuya matrices vary the datapoint value, while the simulated
// device identity and endpoints usually stay the same. Keep a single prepared
// definition per direction. Devices and converter state remain case-local.
function matrixDefinition() {
  let previousIdentity;
  let previousDefinition;
  return async (fixture, device) => {
    if (!fixture.catalogAudit || !fixture.topology ||
        !["tuya_dp_wire", "tuya_stepped_write"].includes(fixture.domain)) {
      return reference.findByDevice(device);
    }
    const identity = JSON.stringify([
      device.modelID, device.manufacturerName, device.manufacturerID,
      device.type, device.powerSource, device.softwareBuildID, device.ieeeAddr,
      fixture.topology,
    ]);
    if (identity !== previousIdentity) {
      previousDefinition = await reference.findByDevice(device);
      previousIdentity = identity;
    }
    return previousDefinition;
  };
}
const inboundDefinition = matrixDefinition();
const outboundDefinition = matrixDefinition();
const tuya = require(join(upstream, "dist/lib/tuya.js"));
const modern = require(join(upstream, "dist/lib/modernExtend.js"));
const philips = require(join(upstream,"dist/lib/philips.js"));
const {ikeaLight} = require(join(upstream,"dist/lib/ikea.js"));
const transformModel = "ZHUB-DIFF-TUYA";
const transformVendor = "ZHUB-DIFF";
const transformProfile = {
  model: transformModel, manufacturer: transformVendor, vendor: "Test", card:"sensor", description:"Signed Tuya fixture",
  features:[{key:"temperature",label:"Temperature",place:"config",dp:1,writable:true,
    kind:{type:"transform",unit:"°C",min:-12.8,max:12.7,
      operations:[{op:"signed",width:8},{op:"scale",multiply:1,divide:10,offset:0}],
      encode:[{op:"inverse_scale",multiply:1,divide:10,offset:0},{op:"round",mode:"nearest"},{op:"signed_bits",width:8}]}}],
};
const fixtures = [];
function attribute(model, cluster, attr, type, values, manufacturer, extra={}) {
  for (const value of values) {
    const wire = Buffer.alloc(type === 0x39 ? 10 : [0x19,0x21,0x29].includes(type) ? 8 : 7);
    wire.set([0x18, 1, 0x0a]);
    wire.writeUInt16LE(attr, 3);
    wire[5] = type;
    if (type === 0x39) wire.writeFloatLE(value, 6);
    else if (type === 0x29) wire.writeInt16LE(value, 6);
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
for (const profile of entries) {
  const zone = profile.extends?.find(extension => extension.type === "ias_zone" && extension.hidden_flags);
  if (!zone) continue;
  const {model, manufacturer} = profile;
  for (const status of [0, 1, 2, 4, 8, 13, 0x03f0, 0xffff]) {
    fixtures.push({name:`${model}/IAS notification/${status}`,model,manufacturer,cluster:0x0500,
      generated:true,legacyIas:true,data:[0x19,0,0,status & 0xff,status >> 8,0,0,0,0]});
  }
  for (const status of [0, 13, 0x03f0]) {
    const extra = {generated:true,legacyIas:true,expectNoConverter:zone.notification_only};
    attribute(model,0x0500,2,0x19,[status],manufacturer,extra);
    fixtures.push({name:`${model}/IAS read response/${status}`,model,manufacturer,cluster:0x0500,
      ...extra,data:[0x18,0,1,2,0,0,0x19,status & 0xff,status >> 8]});
  }
  if (zone.legacy_battery) {
    const series = {series:`ias:${model}/${manufacturer ?? ""}`,generated:true,legacyIas:true};
    fixtures.push({name:`${model}/IAS sequence/alarm`,model,manufacturer,cluster:0x0500,
      ...series,data:[0x19,0,0,9,0,0,0,0,0]});
    attribute(model,0x0500,2,0x19,[0],manufacturer,{...series,expectNoConverter:true});
    fixtures.push({name:`${model}/IAS sequence/clear battery alarm`,model,manufacturer,cluster:1,
      ...series,data:[0x18,0,0x0a,0x3e,0,0x1b,0,0,0,0]});
    attribute(model,1,0x21,0x20,[119,255],manufacturer,series);
    const extra = {generated:true,legacyIas:true};
    attribute(model,1,0x21,0x20,[0,1,198,200,254,255],manufacturer,extra);
    attribute(model,1,0x20,0x20,[0,29,254,255],manufacturer,extra);
    for (const status of [0,1,1 << 4,1 << 10,1 << 15,1 << 23,1 << 24,0xffffffff]) {
      const data = Buffer.from([0x18,0,0x0a,0x3e,0,0x1b,0,0,0,0]);
      data.writeUInt32LE(status,6);
      fixtures.push({name:`${model}/battery alarm/${status}`,model,manufacturer,cluster:1,
        ...extra,data:[...data]});
    }
  }
}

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

for (const profile of entries.filter(p=>p.extends?.some(item=>item.type === "remote_on_off" && !item.commands.includes("tuya_scene"))).slice(0,4)) {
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

const philipsModel = "ZHUB-DIFF-PHILIPS";
const philipsProfile = {model:philipsModel,vendor:"Test",description:"Philips effect fixture",card:"light",
  extends:[{type:"light",brightness:true},{type:"philips_effects",color:true,gradient:true}]};
for (const [name,data] of [["fireplace",[0x21,0,1,2]],["candle",[0x20,0,1]],["stop",[0x20,0,0]]]) {
  fixtures.push({name:`Philips/effect/${name}`,model:philipsModel,cluster:0xfc03,generated:true,feature:"effect",
    data:[0x1c,0x0b,0x10,1,0x0a,2,0,0x41,data.length,...data]});
}
for (const [name, fields] of [
  ["both-parameter-groups",{effectType:2,effectSpeed:0.5,gradientParams:{scale:1.5,offset:2},
    gradientColors:{style:4,colors:[{x:0.20,y:0.30},{x:0.62,y:0.29}]}}],
  ["with-standard-fields",{onOff:true,brightness:107,colorMirek:270,colorXY:{x:0.26,y:0.32},fadeSpeed:25}],
]) {
  const data = [...new Uint8Array(philips.EncodeManuSpecificPhilips2(fields))];
  fixtures.push({name:`Philips/report/${name}`,model:philipsModel,cluster:0xfc03,generated:true,
    feature:"gradient",data:[0x1c,0x0b,0x10,1,0x0a,2,0,0x41,data.length,...data]});
}
if (entries.some(profile => profile.model === "LOM001")) {
  attribute("LOM001",6,0,0x10,[1,0],undefined,{generated:true,feature:"state"});
}
const ikeaModel = "ZHUB-DIFF-IKEA";
const ikeaProfile = {model:ikeaModel,vendor:"Test",description:"Firmware transition fixture",card:"light",
  ikea_off_transition:true,ikea_unfreeze:true,extends:[{type:"light",brightness:true,color_temp:{min:250,max:454}}]};
const colorCases = [
  {model:"ZHUB-DIFF-XY", xy:true},
  {model:"ZHUB-DIFF-HS", xy:true, hs:true},
  {model:"ZHUB-DIFF-ENHANCED-HS", xy:true, hs:true, enhanced_hue:true, apply_red_fix:true},
  {model:"ZHUB-DIFF-COLOR-SYNC", xy:true, hs:true, enhanced_hue:true, ct:true},
];
const byColorModel = new Map(colorCases.map(item=>[item.model,item]));
const colorProfiles = colorCases.map(({model,ct,...color})=>({model,vendor:"Test",description:"Standard color fixture",card:"light",
  extends:[{type:"light",brightness:true,effect:true,color,...(ct && {color_temp:{min:153,max:500}})}]}));
const colorReference = ({model,hs,enhanced_hue,apply_red_fix,ct})=>reference.prepareDefinition({
  model,vendor:"Test",description:"Standard color fixture",
  extend:[modern.light({effect:true,powerOnBehavior:false,color:{modes:hs?["xy","hs"]:["xy"],enhancedHue:!!enhanced_hue,applyRedFix:!!apply_red_fix},...(ct && {colorTemp:{range:[153,500]}})})],
});
for (const cap of colorCases) {
  const {model,hs,enhanced_hue}=cap;
  const extra={series:model,feature:"color",generated:true};
  attribute(model,0x0300,8,0x30,[hs?0:1],undefined,extra);
  if (!hs) {
    attribute(model,0x0300,3,0x21,[28000],undefined,extra);
    attribute(model,0x0300,4,0x21,[21000],undefined,extra);
    attribute(model,0x0300,3,0x21,[35000],undefined,extra);
  } else {
    attribute(model,0x0300,enhanced_hue?0x4000:0,enhanced_hue?0x21:0x20,[enhanced_hue?50000:150],undefined,extra);
    attribute(model,0x0300,1,0x20,[180],undefined,extra);
  }
}

for (const color_sync of [true,false]) {
  const model = "ZHUB-DIFF-COLOR-SYNC";
  const extra = {series:`${model}/${color_sync}`,feature:"color",color_sync,generated:true};
  attribute(model,0x0300,8,0x30,[1],undefined,extra);
  attribute(model,0x0300,3,0x21,[28000],undefined,extra);
  attribute(model,0x0300,4,0x21,[21000],undefined,extra);
  attribute(model,0x0300,8,0x30,[2],undefined,extra);
  attribute(model,0x0300,7,0x21,[250,370,500],undefined,extra);
}
const colorVendors = new Set();
const catalogColors = entries.filter(profile => {
  if (!profile.extends?.some(item=>item.type==="light" && item.color) || colorVendors.has(profile.vendor)) return false;
  colorVendors.add(profile.vendor);
  return true;
}).slice(0,5);
const colorModels = new Set([...colorCases.map(c=>c.model),...catalogColors.map(c=>c.model)]);
for (const profile of catalogColors) {
  const options=profile.extends.find(item=>item.type==="light");
  const model=profile.model, manufacturer=profile.manufacturer;
  const extra={series:`color:${model}/${manufacturer??""}`,feature:"color",generated:true};
  attribute(model,0x0300,8,0x30,[1],manufacturer,extra);
  attribute(model,0x0300,3,0x21,[28000],manufacturer,extra);
  attribute(model,0x0300,4,0x21,[21000],manufacturer,extra);
  if (options.color_temp) {
    attribute(model,0x0300,8,0x30,[2],manufacturer,extra);
    attribute(model,0x0300,7,0x21,[250],manufacturer,extra);
  }
}

const physicalRangeVendors = new Set();
const physicalRangeProfiles = entries.filter(profile => {
  if (!profile.extends?.some(item => item.type === "light" && item.color_temp && item.color_temp.min === undefined)
      || physicalRangeVendors.has(profile.vendor)) return false;
  physicalRangeVendors.add(profile.vendor);
  return true;
}).slice(0, 5);
for (const {model, manufacturer} of physicalRangeProfiles) {
  attribute(model,0x0300,7,0x21,[250,370],manufacturer,{feature:"color_temp",generated:true});
}

const floatProfiles = entries.filter(profile => profile.features?.some(feature => feature.zcl?.data_type === 0x39));
for (const {model, manufacturer, features} of floatProfiles) {
  for (const {key, zcl} of features.filter(feature => feature.zcl?.data_type === 0x39)) {
    attribute(model,zcl.cluster,zcl.attribute,0x39,[0,0.00042,0.0012345],manufacturer,
      {feature:key,endpoint:zcl.endpoint,generated:true});
  }
}

const seriesAttrs = new Map();
const seriesState = new Map();
const endpointReference = () => reference.prepareDefinition({model:endpointModel,vendor:"Test",description:"Endpoint fixture",
  extend:[modern.deviceEndpoints({endpoints:{other:1,remote:11}}),modern.numeric({
    name:"threshold",description:"Threshold",cluster:"msTemperatureMeasurement",attribute:{ID:0x0210,type:0x21},
    endpointNames:["remote"],valueMin:1,valueMax:100,access:"ALL",
  })]});
for (const fixture of audit.inbound) fixtures.push(fixture);
for (const [index, fixture] of fixtures.entries()) {
  fixture.data[(fixture.data[0] & 4) ? 3 : 1] = (index + 1) & 0xff;
  // Herdsman's transaction cache outlives clearGlobalStore(). Independent
  // tests must not look like retransmits when an 8-bit sequence wraps.
  if (!fixture.series) {
    fixture.reference_ieee = "0x00124b00" + (1 + Math.floor(index / 256)).toString(16).padStart(8,"0");
  }
}
reference.setLogger({debug() {}, info() {}, warning() {}, error() {}});

async function runReference(fixture, options = {}) {
  reference.clearGlobalStore();
  if (fixture.color_sync != null) options = {color_sync:fixture.color_sync,...options};
  const attributes = fixture.series ? (seriesAttrs.get(fixture.series) ?? {}) : {};
  // Static scale factors are also saved by configure() in Herdsman's
  // endpoint cache. Restore them for electrical reports on fixed profiles.
  const cachedMeter = fixture.meter_case || fixture.catalogAudit && [0x0702,0x0b04].includes(fixture.cluster)
    ? audit.meter_attributes?.[fingerprint(fixture)] : undefined;
  const hooks = {getClusterAttributeValue(cluster,key) {
    if (fixture.color_range && (cluster === "lightingColorCtrl" || cluster === 0x0300)) {
      if (key === "colorTempPhysicalMin") return fixture.color_range[0];
      if (key === "colorTempPhysicalMax") return fixture.color_range[1];
    }
    if (fixture.meter_override) {
      const definition=Zcl.Utils.getCluster(cluster);
      if (definition.ID===fixture.cluster) return fixture.meter_override[definition.attributes[key]?.ID];
    }
    if (cachedMeter || fixture.meter_factors) {
      const definition = Zcl.Utils.getCluster(cluster);
      const configured = cachedMeter?.[JSON.stringify([this.ID,definition.ID,key])];
      if (configured !== undefined) return configured;
      if (definition.ID === fixture.cluster && fixture.meter_factors?.includes(definition.attributes[key]?.ID)) return 10;
    }
    return attributes[key];
  }};
  const device = fixture.topology ? createDevice(fixture,fixture.topology,hooks,customClusters(fixture)) :
    {ieeeAddr:"0x00124b0000000001", modelID:fixture.model, manufacturerName:fixture.manufacturer,
      type:"Router", endpoints:[{...hooks,ID:fixture.endpoint??1,inputClusters:[fixture.cluster],outputClusters:[],
        getDevice:()=>device}],getEndpoint:()=>device.endpoints[0]};
  if (fixture.reference_ieee) device.ieeeAddr = fixture.reference_ieee;
  const endpoint = device.getEndpoint(fixture.endpoint ?? 1);
  if (!endpoint) throw new Error("Missing reference fixture endpoint");
  if (fixture.model === philipsModel) {
    const payload = Buffer.from(fixture.data);
    return philips.manuSpecificPhilips2Fz.convert({}, {data:{state:payload.subarray(9)}},()=>{}, {}, {device,state:{}});
  }
  const mapped = fixture.model === transformModel ? reference.prepareDefinition({
    model: transformModel, vendor: "Test", description: "Signed Tuya fixture",
    extend: [tuya.modernExtend.tuyaBase({dp:true})],
    meta: {tuyaDatapoints: [[1, "temperature", tuya.valueConverterBasic.twosComplementWithBitsizeScaled(8, 10)]]},
  }) : fixture.model === endpointModel ? endpointReference()
    : fixture.model === meterModel ? reference.prepareDefinition({model:meterModel,vendor:"Test",description:"Meter fixture",
      extend:[modern.electricityMeter({cluster:"electrical",configureReporting:false,voltage:false,current:false})]})
    : byColorModel.has(fixture.model) ? colorReference(byColorModel.get(fixture.model))
    : await inboundDefinition(fixture, device);
  if (!mapped) throw new Error(`No Zigbee2MQTT definition for ${fixture.name}`);
  const wire = Buffer.from(fixture.data);
  let registry=customClusters(fixture);
  if (fixture.isolated_inching_codec) {
    // A converter can be present in fromZigbee without its cluster being
    // registered. Exercise its codec in isolation, never change the device.
    assert.equal(fixture.domain,"tuya_inching_codec");
    assert.equal(fixture.cluster,0xe000);
    assert.equal(registry.manuSpecificTuya4,undefined);
    assert.ok(mapped.fromZigbee.includes(tuya.fz.inchingSwitch));
    const isolated={};
    for (const callback of tuya.clusters.addTuyaCommonPrivateCluster().onEvent)
      await callback({type:"start",data:{device:{addCustomCluster(name,definition){isolated[name]=definition;}}}});
    assert.equal(isolated.manuSpecificTuya4.attributes.inching.ID,0xd003);
    registry=isolated;
  }
  const frame = Zcl.Frame.fromBuffer(fixture.cluster, Zcl.Header.fromBuffer(wire), wire, registry);
  const type = frame.command.name === "report" ? "attributeReport" : frame.command.name === "readRsp" ? "readResponse" :
    `command${frame.command.name[0].toUpperCase()}${frame.command.name.slice(1)}`;
  const data = ["attributeReport","readResponse"].includes(type) ? Object.fromEntries(frame.payload
    .filter(item => item.status === undefined || item.status === 0).map(item =>
    [Object.values(frame.cluster.attributes).find(attr => attr.ID === item.attrId)?.name ?? item.attrId, item.attrData])) : frame.payload;
  if (fixture.series && type === "attributeReport") {
    Object.assign(attributes, data);
    seriesAttrs.set(fixture.series, attributes);
  }
  if (fixture.application_version !== undefined) {
    device.genBasic.appVersion = fixture.application_version;
  }
  const msg = { device, endpoint, type, data, groupID: fixture.group ?? 0, cluster: frame.cluster.name,
    meta: { zclTransactionSequenceNumber: frame.header.transactionSequenceNumber, rawData: wire } };
  const state = fixture.series ? {...seriesState.get(fixture.series)} : {};
  const converters = mapped.fromZigbee.map((item,index)=>({item,index}))
    .filter(({item}) => item.cluster === msg.cluster && item.type.includes(type));
  if (!converters.length && !fixture.expectNoConverter) throw new Error(`No converter for ${fixture.name}`);
  if (converters.length && fixture.expectNoConverter) throw new Error(`Unexpected converter for ${fixture.name}`);
  if (fixture.catalogAudit) fixture.converter_indices = converters.map(({index})=>index);
  const observed = new Set(), producers = {};
  for (const {item,index} of converters) {
    const publish = value => {
      for (const [key,field] of Object.entries(value ?? {})) {
        if (field === undefined) continue;
        observed.add(key);
        if (fixture.catalogAudit) {
          const indices = producers[key] ??= [];
          if (!indices.includes(index)) indices.push(index);
        }
      }
      // The Zigbee2MQTT MQTT state cache deep-merges the converter update.
      // The color-cache sequences compare that published state.
      if (fixture.color_sync != null && value?.color && state.color) {
        value = {...value,color:{...state.color,...value.color}};
      }
      Object.assign(state,value);
    };
    publish(await item.convert(mapped, msg, publish, options, { device, state: colorModels.has(fixture.model) || fixture.series && fixture.color_sync != null ? {...state} : {}, mapped }));
  }
  if (fixture.catalogAudit) fixture.property_producers = producers;
  if (type === "commandMcuVersionResponse") {
    state.firmware = device.genBasic.swBuildId ?? null;
  }
  fixture.observed_properties = [...observed];
  if (fixture.series) seriesState.set(fixture.series, state);
  // Compare the published JSON, where converters' undefined keys are omitted.
  return JSON.parse(JSON.stringify(state));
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
  {state:"ON",brightness:120,color_temp:250,transition:1.25},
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
const fixtureFingerprints = new Set(fixtures.filter(fixture => fixture.manufacturer !== null).map(fingerprint));
const writableProfiles = new Set();
for (const profile of entries) {
  if (writableProfiles.size >= 4) break;
  if (!fixtureFingerprints.has(fingerprint(profile))) continue;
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

for (const {model, manufacturer, features} of floatProfiles) {
  const clusters = [...new Set([0,1,3,...features.flatMap(feature => feature.zcl ? [feature.zcl.cluster] : [])])];
  for (const feature of features.filter(feature => feature.zcl?.data_type === 0x39 && feature.zcl.report)) {
    outbound.push({name:`${model}/float-reporting/${feature.key}`,model,manufacturer,
      endpoint:feature.zcl.endpoint ?? 1,clusters,message:{},light:false,generated:true,
      reporting:{},reporting_cluster:feature.zcl.cluster});
  }
}

for (const cap of colorCases) {
  const {model, hs, apply_red_fix}=cap;
  commandCases(model,[6,8,0x0300],[
    {color:{x:0.29,y:0.41}},{color:"#30aaff",transition:2.3},{color:{r:101,g:42,b:255}},
    {brightness:210,color:{x:0.3,y:0.4},transition:1.4},
    ...(hs?[{color:{hue:120,saturation:85}},{color:{h:90,s:55,v:70},transition:1.1},
      {color:{hue:265,direction:1}},{color:{saturation:56}}]:[{color:{hue:230,saturation:70}}]),
    ...(apply_red_fix?[{color:{x:0.701,y:0.299}}]:[]),
  ],{light:true,generated:true});
}

for (const {model,manufacturer,extends:extensions} of catalogColors) {
  const options=extensions.find(item=>item.type==="light");
  const clusters=[6,8,0x0300,3];
  commandCases(model,clusters,[
    {color:"#aa33fe",transition:0.5},{color:{x:0.37,y:0.43}},
    ...(options.brightness?[{brightness:150,color:{x:0.4,y:0.38},transition:1.3}]:[]),
    ...(options.color.hs?[{color:{hue:200,saturation:80}}]:[]),
    ...(options.color_temp?[{color_temp:250}]:[]),
    ...(options.effect?[{effect:"blink"},{effect:"colorloop",transition:11},{effect:"stop_colorloop"}]:[]),
  ],{manufacturer,light:true,generated:true});
  commandCases(model,clusters,[{color_options:{execute_if_off:true}},{color_options:{execute_if_off:false}}],
    {manufacturer,generated:true});
}
commandCases(colorCases[1].model,[6,8,0x0300],[
  {hue_move:20},{saturation_move:-40},{hue_move:"stop"},{hue_step:15,transition:0.1},{saturation_step:-9},
],{light:true,generated:true});

commandCases(philipsModel,[3,0xfc03],[{effect:"fireplace"},{effect:"candle"},{effect:"colorloop"},
  {effect:"finish_effect"},{effect:"blink"}],{generated:true});
commandCases(philipsModel,[0xfc03],[
  {gradient:["#663399","#bbee77"]},
  {gradient:["#000000","#ff0000","#0000ff"],gradient_style:"mirrored",transition:2.5},
  {gradient:["#ffffff"],gradient_style:"scattered"},
  {gradient:Array(9).fill("#234567")},
  {gradient:Array(10).fill("#234567")},
],{generated:true});
for (const message of [{brightness:50},{brightness_move:25}]) {
  outbound.push({name:`IKEA/unfreeze/${Object.keys(message)[0]}`,model:ikeaModel,clusters:[6,8,0x300],endpoint:11,
    message,prior_message:{color_temp:300,transition:20},light:true,generated:true});
}
commandCases("ZBT-CCTLight-A0001",[6,8,0x300],[
  {brightness_step:8,transition:0.15},{brightness_step:-21},{brightness_step_onoff:0},
  {brightness_step_onoff:-7,transition:1.3},{brightness_move:-25},{brightness_move_onoff:25},
  {brightness_move:"stop"},{brightness_move_onoff:0},{brightness_move:256},{brightness_step:-256},
  {state:null,brightness:63},{state:null,brightness:0},{brightness:18.75,transition:0.15},
  {brightness:255,transition:6553.5},{brightness:12,transition:6553.6},{brightness:256},
],{light:true});
outbound.push({name:"IKEA/combined brightness and color temperature",model:ikeaModel,
  manufacturer:"IKEA of Sweden",manufacturerId:Zcl.ManufacturerCode.IKEA_OF_SWEDEN,clusters:[6,8,0x300],endpoint:11,
  message:{state:"ON",brightness:75,color_temp:350,transition:1.2},light:true,generated:true});
for (const message of [{brightness:1},{state:null,brightness:140,transition:1.3},
  {brightness_move_onoff:-25},{brightness_step:5,transition:0.15}]) {
  outbound.push({name:`Level group/${JSON.stringify(message)}`,model:"ZBT-CCTLight-A0001",
    clusters:[6,8,0x300],endpoint:11,group_id:29,message,light:true,initial_off:true});
}
for (const firmware of ["1.0.012","1.0.013","1.1.1.0-5.7.2.0","2.3.092"]) {
  outbound.push({name:`IKEA/off-with-transition/${firmware}`,model:ikeaModel,clusters:[6,8],endpoint:11,
    message:{state:"OFF",transition:1},light:true,firmware,initial_off:true,generated:true});
}
if (entries.some(profile => profile.model === "LOM001")) {
  commandCases("LOM001",[6],[{state:"ON"},{state:"OFF"}],{light:true,generated:true});
  commandCases("LOM001",[6],[{power_on_behavior:"previous"}],{generated:true});
}
const ikeaGenerated = entries.find(profile=>profile.ikea_restore_on_announce && !profile.ikea_unfreeze);
if (ikeaGenerated) {
  commandCases(ikeaGenerated.model,[6,8],[{brightness:75,transition:1}],{light:true,generated:true});
  commandCases(ikeaGenerated.model,[6,8],[{level_config:{current_level_startup:"previous",execute_if_off:true}}],{generated:true});
}
for (const profile of entries.filter(profile=>profile.ikea_via_color)) {
  if (profile.model !== "TRADFRI bulb GU10 CWS 345lm") continue;
  commandCases(profile.model,[6,8,0x300],[
    {color_temp:300,transition:1.5},{color_temp:400},{color_temp_percent:75},{color_temp:"neutral"},
  ],{light:true,generated:true});
}
for (const [name,message,initialEffect,options] of [
  ["rgb-level-transition",{state:"ON",brightness:100,color:"#663399",transition:2}],
  ["hs-level",{brightness_percent:72,color:{hue:240,saturation:80}}],
  ["effect-color-and-deferred-level",{effect_color:{x:0.3,y:0.31},brightness:110},"fireplace"],
  ["keep-active-effect",{color:{x:0.3,y:0.4},brightness:130},"candle",{effect_color_mode:"update"}],
  ["gradient-params",{effect_speed:0.5,gradient_scale:1.5,gradient_offset:2}],
  ["color-temperature",{color_temp:250,transition:1}],
  ["zero-brightness",{brightness:0,transition:0}],
  ["maximum-brightness",{brightness:255,transition:6553.5}],
  ["xy-and-temperature-edges",{color:{x:0,y:1},color_temp:500}],
  ["upper-parameter-bounds",{effect_speed:1,gradient_scale:31.875,gradient_offset:32}],
  ["lower-parameter-bounds",{effect_speed:-1,gradient_scale:-1,gradient_offset:0.0625}],
]) {
  outbound.push({name:`Philips/atomic/${name}`,model:philipsModel,clusters:[6,8,0x300,0xfc03],endpoint:11,
    message,light:false,generated:true,initial_effect:initialEffect,
    philips_options:{hue_native_control:true,...options}});
}
for (const message of [{effect:"candle",color:"#663399",effect_speed:0},{effect:"fireplace",effect_speed:1}]) {
  outbound.push({name:`Philips/effect-with-parameters/${JSON.stringify(message)}`,model:philipsModel,clusters:[0xfc03],
    endpoint:11,message,light:false,generated:true,philips_effect_only:true});
}
commandCases(philipsModel,[0xfc03],Object.keys(philips.gradientScenes).map(gradient_scene=>({gradient_scene})),{generated:true});
for (const message of [
  {hue_power_on_behavior:"recover"},
  {hue_power_on_behavior:"on",hue_power_on_brightness:255,hue_power_on_color:"#663399"},
  {hue_power_on_behavior:"on",hue_power_on_color_temperature:300},
  {hue_power_on_behavior:"off"},
]) {
  outbound.push({name:`Philips/startup/${JSON.stringify(message)}`,model:philipsModel,clusters:[6,8,0x300,0xfc03],endpoint:11,
    message,light:false,generated:true,philips_power_capabilities:0x18});
}
const generatedHue = entries.find(profile => profile.vendor === "Philips" && profile.extends?.some(item=>item.type==="philips_effects" && item.gradient));
if (generatedHue) {
  commandCases(generatedHue.model,[0xfc03],[{gradient_scene:"blossom"},{gradient:["#ff0000","#0000ff"],transition:1.2}],{generated:true});
}
for (const fixture of outbound) {
  const profile = catalogColors.find(profile=>profile.model===fixture.model && profile.manufacturer===fixture.manufacturer);
  const config = profile?.extends.find(item=>item.type==="light")?.color_temp;
  if (config?.min !== undefined) fixture.color_range=[config.min,config.max];
}

for (const {model, manufacturer} of physicalRangeProfiles) {
  for (const message of [{color_temp:120},{color_temp:535,transition:1.2},{color_temp:575},{color_temp_percent:100}]) {
    outbound.push({name:`${model}/physical-range/${JSON.stringify(message)}`,model,manufacturer,clusters:[6,8,0x0300],
      message,light:true,generated:true,endpoint:11,color_range:[140,550]});
  }
}

function framesOnly(result) {
  return result.rejected ? {rejected:true,frames:result.frames ?? []} : {frames:result.frames};
}

// Parity keeps the first shard's regression results for every subsequent
// shard. Keep the generated inbound sequence numbers and identities intact.
if (audit.skipRepresentativeRegression === true) {
  fixtures.splice(0,fixtures.length-audit.inbound.length);
  outbound.length=0;
}
for (const fixture of audit.outbound) outbound.push(fixture);

async function outboundReference(fixture) {
  reference.clearGlobalStore();
  const frames = [];
  const registry = customClusters(fixture);
  const clusterDefinition = (key,manufacturer) => Zcl.Utils.getCluster(key,manufacturer,registry);
  function record(endpointId, frameType, clusterKey, command, payload, options={}) {
    const frame = Zcl.Frame.create(frameType, Zcl.Direction.CLIENT_TO_SERVER,
      options.disableDefaultResponse ?? false, options.manufacturerCode, 0, command, clusterKey, payload, registry);
    let bytes = frame.toBuffer().subarray(frame.header.length);
    if (frame.cluster.ID === 0xef00) bytes = bytes.subarray(2); // Tuya's independent transaction sequence
    frames.push({endpoint:endpointId,frame_type:frameType,cluster:frame.cluster.ID,command:frame.command.ID,
      manufacturer:frame.header.manufacturerCode ?? null,payload:[...bytes]});
  }
  const attrId = (cluster,key,manufacturer) => /^\d+$/.test(key) ? Number(key) : clusterDefinition(cluster,manufacturer).attributes[key]?.ID;
  const hooks = {
    constructor:{name:"Endpoint"}, meta:{}, ID:fixture.endpoint, inputClusters:fixture.clusters, outputClusters:[],
    getDevice:()=>device, supportsInputCluster(key) {return this.inputClusters.includes(key === "manuSpecificPhilips2" ? 0xfc03 : clusterDefinition(key).ID);},
    supportsOutputCluster:()=>false,
    getInputClusters() {return this.inputClusters.map(cluster=>clusterDefinition(cluster));},
    saveClusterAttributeKeyValue() {}, save() {},
    getClusterAttributeValue(cluster,key) {
      if (fixture.reporting) return fixture.reporting[attrId(cluster,key)];
      return ({colorCapabilities:fixture.philips_power_capabilities,colorTempPhysicalMin:fixture.color_range?.[0]??153,colorTempPhysicalMax:fixture.color_range?.[1]??500,currentLevel:fixture.initial_brightness ?? 100,onLevel:fixture.on_level ?? 255,onOff:fixture.initial_off ? 0 : 1})[key];
    },
    async command(cluster,name,payload,options) {
      if (cluster === "manuSpecificPhilips2" && name === "multiColor") {
        frames.push({endpoint:this.ID,frame_type:1,cluster:0xfc03,command:0,
          manufacturer:Zcl.ManufacturerCode.SIGNIFY_NETHERLANDS_B_V,payload:[...payload.data]});
        return;
      }
      record(this.ID, Zcl.FrameType.SPECIFIC,cluster,name,payload,options);
    },
    async write(cluster,attributes,options) {
      const payload = Object.entries(attributes).map(([key,attr])=>({
        attrId:attrId(cluster,key,options?.manufacturerCode),
        dataType:typeof attr === "object" ? attr.type : clusterDefinition(cluster,options?.manufacturerCode).attributes[key].type,
        attrData:typeof attr === "object" ? attr.value : attr,
      }));
      record(this.ID, Zcl.FrameType.GLOBAL,cluster,"write",payload,options);
    },
    async bind() {},
    async configureReporting(cluster, fields) {
      const attributes = clusterDefinition(cluster).attributes;
      record(this.ID, Zcl.FrameType.GLOBAL,cluster,"configReport",fields.map(field=>({
        direction:0,attrId:attrId(cluster,field.attribute),dataType:attributes[field.attribute].type,
        minRepIntval:field.minimumReportInterval,maxRepIntval:field.maximumReportInterval,repChange:field.reportableChange,
      })));
    },
    async read(cluster,attributes,options) {
      if (!fixture.reporting) {
        try {
          const definition = clusterDefinition(cluster,options?.manufacturerCode);
          const manufacturerCode = readManufacturerCode(definition,attributes,options);
          record(this.ID, Zcl.FrameType.GLOBAL,cluster,"read",attributes.map(key=>({attrId:attrId(cluster,key,manufacturerCode)})),
            {...options,manufacturerCode});
        } catch (error) {
          if (fixture.catalogAudit) fixture.mock_error = error.message;
          throw error;
        }
      }
      return Object.fromEntries(attributes.map(key=>[key,this.getClusterAttributeValue(cluster,key)]));
    },
  };
  let device, endpoint;
  if (fixture.topology) {
    const {ID,inputClusters,outputClusters,...methods} = hooks;
    device = createDevice(fixture,fixture.topology,methods,registry);
    endpoint = device.getEndpoint(fixture.endpoint);
  } else {
    endpoint = hooks;
    device = {ieeeAddr:"0x00124b0000000001",modelID:fixture.model,manufacturerName:fixture.manufacturer,
      manufacturerID:fixture.manufacturerId ?? 0,softwareBuildID:fixture.firmware,powerSource:"Mains (single phase)",type:"Router",endpoints:[endpoint],
      getEndpoint:()=>endpoint,save() {}};
  }
  if (!endpoint) throw new Error("Missing outbound reference endpoint");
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
  } else if (fixture.model === philipsModel) {
    mapped = reference.prepareDefinition({model:philipsModel,vendor:"Test",description:"Effect fixture",
      extend:[philips.m.light({color:true,gradient:true,colorTemp:{range:[153,500]}})]});
  } else if (fixture.model === ikeaModel) {
    mapped = reference.prepareDefinition({model:ikeaModel,vendor:"Test",description:"Firmware fixture",extend:[ikeaLight({colorTemp:true})]});
  } else if (byColorModel.has(fixture.model)) {
    mapped = colorReference(byColorModel.get(fixture.model));
  } else {
    mapped = await outboundDefinition(fixture, device);
  }
  if (!mapped) throw new Error(`Missing outbound Zigbee2MQTT definition: ${fixture.model}`);
  if (fixture.tuya_snapshot) {
    // The resolved Configure run has no query. Serialize the independent
    // wire contract separately so this frame never becomes a strict match.
    if (fixture.tuya_snapshot!=="complete") await endpoint.command("manuSpecificTuya","dataQuery",{});
    return {frames:[],snapshot_contract:frames};
  }
  if (fixture.tuya_announce) {
    await mapped.onEvent({type:"deviceAnnounce",data:{device,state:{},options:{}}});
    return {frames};
  }
  if (fixture.ikea_restore) {
    const {reports,reference_state}=fixture.ikea_restore;
    for (const endpoint of device.endpoints) endpoint.configuredReportings=reports.filter(report=>report.endpoint===endpoint.ID).map(report=>({
      cluster:clusterDefinition(report.cluster),attribute:{name:report.attribute},
      minimumReportInterval:report.minimum_report_interval,maximumReportInterval:report.maximum_report_interval,
      reportableChange:report.reportable_change,
    }));
    await mapped.onEvent({type:"deviceAnnounce",data:{device,state:reference_state,options:{}}});
    return {frames};
  }
  if (fixture.reporting) {
    if (!mapped.configure) throw new Error("Missing Zigbee2MQTT reporting setup");
    await mapped.configure(device,{ID:1},mapped);
    return {frames:frames.filter(frame=>frame.cluster === fixture.reporting_cluster)};
  }
  const alias = key => fixture.model === endpointModel ? key.replace(/_remote$/, "") :
    fixture.channel && key.endsWith(`_${fixture.channel}`) ? key.slice(0,-fixture.channel.length-1) : key;
  const entity = fixture.group_id == null ? endpoint : {
    constructor:{name:"Group"}, groupID:fixture.group_id, members:[endpoint],
    async command(cluster,name,payload,options) {
      record(null,Zcl.FrameType.SPECIFIC,cluster,name,payload,options);
      frames.at(-1).group = this.groupID;
    },
  };
  const meta = {mapped:fixture.group_id == null ? mapped : [mapped],device,
    message:Object.fromEntries(Object.entries(fixture.message).map(([key,value])=>[alias(key),value])),
    state:{state:fixture.initial_off?"OFF":"ON",brightness:fixture.initial_brightness ?? 100,level_config:fixture.on_level == null ? undefined : {on_level:fixture.on_level},effect:fixture.initial_effect,gradient:fixture.initial_gradient?.slice()},options:{transition:fixture.transition_option,...fixture.philips_options},endpoint_name:fixture.channel};
  if (fixture.read_key) {
    const key = alias(fixture.read_key);
    const index = fixture.reference_writer ?? mapped.toZigbee.findIndex(item=>item.convertGet && item.key?.includes(key));
    if (fixture.reference_writer!=null && !mapped.toZigbee[index]?.key?.includes(key))
      throw new Error("Wrong channel GET converter");
    if (index < 0) throw new Error(`No GET converter for ${key}`);
    fixture.converter_indices = [index];
    await mapped.toZigbee[index].convertGet(endpoint,key,meta);
    return {frames};
  }
  const converters = new Set();
  try {
    if (fixture.prior_message) {
      const [key,value] = Object.entries(fixture.prior_message)[0];
      const setup = mapped.toZigbee.find(item=>item.convertSet && item.key?.includes(key));
      const previous = await setup.convertSet(endpoint,key,value,{...meta,message:{...fixture.prior_message}});
      Object.assign(meta.state,previous?.state);
      frames.length = 0;
    }
    if (fixture.philips_effect_only) {
      const converter = mapped.toZigbee.find(item=>item.convertSet && item.key?.includes("effect"));
      await converter.convertSet(endpoint,"effect",fixture.message.effect,meta);
      return {frames};
    }
    for (const [property,value] of Object.entries(fixture.message)) {
      const key = alias(property);
      if (key === "transition") continue;
      const converter = fixture.reference_writer!=null ? mapped.toZigbee[fixture.reference_writer] :
        mapped.toZigbee.find(item=>item.convertSet && item.key?.includes(key)) ??
        (fixture.clusters.includes(0xef00) && mapped.toZigbee.find(item=>item.convertSet && !item.key));
      if (!converter || fixture.reference_writer!=null && !converter.key?.includes(key))
        throw new ReferenceError(`No converter for ${key}`);
      if (converters.has(converter)) continue;
      converters.add(converter);
      if (fixture.catalogAudit) (fixture.converter_indices ??= []).push(mapped.toZigbee.indexOf(converter));
      await converter.convertSet(entity,key,value,meta);
    }
    return {frames};
  } catch (error) {
    if (error instanceof ReferenceError) throw error;
    if (frames.length) return {frames,rejected:true,reason:error.message};
    return {rejected:true,reason:error.message};
  }
}

const work = mkdtempSync(join(tmpdir(), "zhub-z2m-reference-"));
// The upstream color converters use unref'ed timers before reading attributes.
const keepAlive = setInterval(() => {}, 1000);
try {
  copyFileSync(resolve(packagePath), join(work, "device-catalog.zpc"));
  writeFileSync(join(work, "fixtures.json"), JSON.stringify(fixtures));
  writeFileSync(join(work, "device-profiles.json"), JSON.stringify({version:1,profiles:[transformProfile,privateProfile,meterProfile,endpointProfile,...colorProfiles,ikeaProfile,philipsProfile]}));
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
  const comparisons = [], auditIncoming = [], auditOutgoing = [];
  for (const [index, fixture] of fixtures.entries()) {
    let expected, error, diagnosis;
    try { expected = await runReference(fixture); }
    catch (failure) {
      error = failure.message;
      if (fixture.catalogAudit && fixture.temperature_domain && error.includes("reading 'x'")) {
        const notes = {category:"reference_color_sync_error", input_domain:fixture.temperature_domain};
        try { notes.reference_without_color_sync = await runReference({...fixture}, {color_sync:false}); }
        catch (fallback) { notes.reference_without_color_sync_error = fallback.message; }
        diagnosis = notes;
      } else if (fixture.catalogAudit && fixture.cluster === 0xef00 && (/not allowed|Expected one of/.test(error))) {
        diagnosis = {category:"reference_rejects_raw_enum"};
      }
    }
    const actual = native[index];
    const functional = diagnosis?.category === "reference_color_sync_error" ?
      temperatureFunctionalEvidence(fixture,actual,diagnosis.reference_without_color_sync,
        Zcl.Utils.getCluster("lightingColorCtrl").attributes.colorTemperature) : undefined;
    const rejectedEnum = error?.match(/^Expected one of: ((?:-?\d+, )*-?\d+), got: '(-?\d+)'$/);
    if (fixture.catalogAudit && rejectedEnum && Number(rejectedEnum[2]) === fixture.input &&
        !rejectedEnum[1].split(", ").map(Number).includes(fixture.input) && Object.keys(actual).length === 0) {
      diagnosis = {category:"reference_rejects_raw_enum"};
    }
    // The MQTT message also keeps Zhub's native keys alongside Z2M aliases.
    if (Object.hasOwn(actual, "state")) delete actual.on;
    if (Object.hasOwn(actual, "brightness")) delete actual.level;
    if (fixture.catalogAudit && actual.level_config) {
      for (const [key,value] of Object.entries(actual.level_config)) {
        if (!Object.hasOwn(expected ?? {},key) && Object.is(actual[key],value)) delete actual[key];
      }
    }
    let matched;
    try { assert.deepEqual(actual, expected); matched = true; }
    catch { matched = false; }
    if (fixture.catalogAudit && !matched && !error && fixture.cluster === 0x0400 && fixture.input === 0xffff &&
        !Object.hasOwn(actual,"illuminance") && Number.isFinite(expected?.illuminance)) {
      diagnosis = {category:"reference_publishes_invalid_zcl_sentinel"};
    }
    if (fixture.catalogAudit && !matched && !error && Object.keys(actual).length===0 &&
        Object.keys(expected??{}).length===1 && fixture.endpoint===1 &&
        ((fixture.cluster===1026 && fixture.input===-32768 && expected.temperature===-327.68) ||
         (fixture.cluster===1029 && fixture.input===65535 && expected.humidity===655.35))) {
      diagnosis={category:"reference_publishes_invalid_zcl_sentinel"};
    }
    if (!matched && !error && fixture.domain==="zcl_battery_percent" && fixture.input>200 && fixture.input<255 &&
        Object.keys(actual).length===0 && Object.keys(expected ?? {}).length===1 && expected.battery===fixture.input/2) {
      diagnosis = {category:"reference_publishes_out_of_range_battery"};
    }
    if (fixture.catalogAudit && !matched && !error && fixture.feature==="pm25" &&
        fixture.cluster===0xef00 && fixture.endpoint===1 && fixture.input<0 &&
        fixture.data.length===13 && fixture.data[5]===2 && fixture.data[6]===2 &&
        Buffer.from(fixture.data).readInt32BE(9)===fixture.input &&
        Object.keys(actual).length===0 && Object.keys(expected ?? {}).length===1 && expected.pm25===fixture.input) {
      diagnosis={category:"reference_publishes_negative_pm25"};
    }
    if (!matched && !error && fixture.tuya_signed8 && (fixture.input < -128 || fixture.input > 255) &&
        Object.keys(actual).length===0 && Object.keys(expected ?? {}).length===1 &&
        expected[fixture.feature]===(fixture.input>=128 ? fixture.input-256 : fixture.input)) {
      diagnosis = {category:"reference_publishes_invalid_tuya_signed8"};
    }
    const {topology, reference_ieee, ...details} = fixture;
    (fixture.catalogAudit ? auditIncoming : comparisons).push({ ...details, expected:expected ?? null, actual, matched,
      status:error ? "unverified" : matched ? "matched" : "different",
      ...(functional && {functional_validation:functional}),
      ...(diagnosis && {diagnosis}), ...(error && {reason:error}), ...(!error && !matched && {reason:"Different MQTT payload"}) });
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
    const {topology, ...details} = fixture;
    const explicitRejection = matched && actual.rejected === true && expected?.rejected === true &&
      !actual.frames.length && !expected.frames?.length;
    const referenceRejectsToggle = expected?.rejected && !expected.frames?.length &&
      Object.values(fixture.message).includes("TOGGLE") &&
      expected.reason?.includes("Key 'TOGGLE' not found in: [ON, OFF]");
    const referenceLacksGet = fixture.read_key && !expected && reason?.startsWith("No GET converter");
    let extension;
    if (fixture.catalogAudit && fixture.tuya_relay_query && !fixture.mock_error && referenceLacksGet && !actual.rejected) {
      const frames = [{endpoint:fixture.endpoint,frame_type:1,cluster:0xef00,command:3,manufacturer:null,payload:[]}];
      if (isDeepStrictEqual(actual.frames,frames)) {
        extension = {category:"tuya_relay_state_query",validated_frames:frames};
      }
    }
    if (fixture.catalogAudit && referenceRejectsToggle && Number.isInteger(fixture.tuya_dp) &&
        typeof fixture.tuya_relay_state === "boolean" && !actual.rejected &&
        fixture.tuya_toggle_case === (fixture.tuya_relay_state ? "on" : "off")) {
      const frames = [{endpoint:fixture.endpoint,frame_type:1,cluster:0xef00,command:0,manufacturer:null,
        payload:[fixture.tuya_dp,1,0,1,Number(!fixture.tuya_relay_state)]}];
      if (isDeepStrictEqual(actual.frames,frames)) {
        extension = {category:"tuya_relay_toggle",validated_frames:frames};
      }
    }
    if (fixture.tuya_snapshot && !matched && !actual.rejected && expected?.snapshot_contract?.length===1 &&
        isDeepStrictEqual(actual.frames,expected.snapshot_contract)) {
      extension={category:"tuya_read_only_initial_snapshot",validated_frames:expected.snapshot_contract};
    }
    if (fixture.catalogAudit && !matched && !expected?.rejected && expected?.frames?.length === 0 &&
        fixture.initial_gradient && Object.keys(fixture.message).length === 1) {
      const styles = {linear:0,scattered:2,mirrored:4};
      const style = styles[fixture.message.gradient_style];
      if (style !== undefined) {
        const payload = [...Buffer.from(philips.encodeGradientColors([...fixture.initial_gradient],{reverse:true,style}),"hex")];
        const frames = [{endpoint:fixture.endpoint,frame_type:1,cluster:0xfc03,command:0,
          manufacturer:Zcl.ManufacturerCode.SIGNIFY_NETHERLANDS_B_V,payload}];
        if (!actual.rejected && framesOnly(actual).frames &&
          isDeepStrictEqual(actual.frames,frames)) {
          extension = {category:"cached_gradient_style",validated_frames:frames};
        }
      }
    }
    const verifiedDefaultRestore=(fixture.ikea_restore?.variant==="defaults" || fixture.tuya_snapshot==="complete") && matched &&
      !actual.rejected && !expected?.rejected && !actual.frames.length && expected?.frames?.length===0;
    const status = fixture.mock_error ? "unverified" : extension ? "intentional_extension" : !expected ? "unverified" :
      explicitRejection ? "matched_rejection" :
      matched && !expected.frames?.length && !verifiedDefaultRestore ? "unverified" : matched ? "matched" : "different";
    if (fixture.mock_error) reason = fixture.mock_error;
    else if (fixture.catalogAudit && status === "different") reason = "Different Zigbee command sequence";
    if (extension) reason = extension.category==="tuya_read_only_initial_snapshot"
      ? "Configure sends no query; the emitted read-only query matches the independent ZCL serializer"
      : extension.category==="tuya_relay_toggle"
      ? "Reference rejects TOGGLE; Zhub sends the inverse value on the verified channel datapoint"
      : extension.category==="tuya_relay_state_query"
      ? "Reference has no GET converter; Zhub requests a fresh Tuya datapoint report"
      : "Reference sends no command; cached colors re-encoded with independently verified Philips2 payload";
    let equivalence;
    if (status==="different" && fixture.capture_mqtt && fixture.gradient_case==="native-effect" &&
        !actual.rejected && !expected?.rejected && actual.frames.length===2 && expected?.frames?.length===2 &&
        [...actual.frames,...expected.frames].every(frame=>frame.endpoint===fixture.endpoint &&
          frame.frame_type===1 && frame.cluster===0xfc03 && frame.command===0 &&
          frame.manufacturer===Zcl.ManufacturerCode.SIGNIFY_NETHERLANDS_B_V)) {
      const [localParams,localEffect]=actual.frames.map(frame=>Buffer.from(frame.payload));
      const [referenceEffect,referenceParams]=expected.frames.map(frame=>Buffer.from(frame.payload));
      if (localParams.length===4 && localParams.readUInt16LE()===0x40 &&
          localEffect.length===5 && localEffect.readUInt16LE()===0xa1 &&
          localEffect.equals(referenceEffect) && referenceParams.length===5 && referenceParams.readUInt16LE()===0xc0) {
        const local=philips.DecodeManuSpecificPhilips2(localParams);
        const ref=philips.DecodeManuSpecificPhilips2(referenceParams);
        const effect=philips.DecodeManuSpecificPhilips2(referenceEffect);
        if (effect.onOff===true && ref.effectSpeed===effect.effectSpeed &&
            isDeepStrictEqual(local.gradientParams,ref.gradientParams)) {
          equivalence={category:"philips2_disjoint_effect_and_gradient_params",
            effect,gradient_parameters:local.gradientParams};
        }
      }
    }
    let diagnosis;
    if (status==="different" && fixture.catalogAudit && actual.rejected && !actual.frames.length &&
        expected?.frames?.some(frame=>frame.cluster===0x0300)) {
      if ((fixture.color_case?.endsWith("reserved-transition") || fixture.ikea_via_color) &&
          fixture.message.transition===6553.5 &&
          actual.reason==="color transition outside its range")
        diagnosis={category:"reference_transmits_reserved_color_transition"};
      if (fixture.color_case==="rgb-invalid" && actual.reason==="expected a six-digit RGB color")
        diagnosis={category:"reference_transmits_invalid_rgb"};
    }
    if (referenceRejectsToggle && (explicitRejection || extension?.category === "tuya_relay_toggle")) {
      diagnosis = {category:"reference_advertises_but_rejects_toggle"};
    } else if (referenceLacksGet) {
      diagnosis = {category:"reference_advertises_get_without_converter"};
    } else if (expected?.rejected && expected.reason?.includes("reading 'x'") && actual.frames.length > 0 &&
               isDeepStrictEqual(expected.frames,actual.frames)) {
      diagnosis = {category:"reference_color_sync_error_after_transmit"};
    }
    (fixture.catalogAudit ? auditOutgoing : outgoing).push({...details,expected:expected ?? null,actual,matched,status,reason,
      ...(extension && {extension}), ...(equivalence && {functional_equivalence:equivalence}), ...(diagnosis && {diagnosis})});
    if (!matched && !fixture.catalogAudit) console.error(fixture.name,{reason,zigbee2mqtt:expected,zhub:actual});
  }
  if (auditPath) {
    writeFileSync(join(dirname(reportPath),"parity-inbound.json"),JSON.stringify(auditIncoming)+"\n");
    writeFileSync(join(dirname(reportPath),"parity-outbound.json"),JSON.stringify(auditOutgoing)+"\n");
  }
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
  clearInterval(keepAlive);
  rmSync(work, {recursive:true, force:true});
}
