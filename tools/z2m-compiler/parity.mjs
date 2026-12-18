import {converterGaps,converterGapMarkdown} from "./converter-gaps.mjs";
import {philipsLifecycle,compareOtaPolicies} from "./philips-parity.mjs";
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { appendFileSync, copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { createDevice, fingerprint, openReference } from "./reference-context.mjs";
import { pack } from "./pack.mjs";
import { compareExposes, normalizeExposes } from "./parity-schema.mjs";
import { valveLifecycle, verifyHueReporting, captureConfigure, compareSetup, ikeaLifecycleContract, tuyaRegistryContract, tuyaSnapshotEndpoint, tuyaNumericBinaryContracts, captureLegacyIasInterview } from "./parity-setup.mjs";
import { buildCases } from "./parity-cases.mjs";
import { sceneTimerContracts, thermostatMeasurements, measurementContracts, sonoffMeasurements, temperatureUnitsContract } from "./measurement-contract.mjs";
import { fingerprintExposes, ts } from "../tuya-catalog/import.mjs";
import { assessBehavior, groupByFingerprint, ikeaLifecycleResult, markdown, summarize, compareExpandedCoverage, describeNewTuyaProfiles } from "./parity-report.mjs";

const [packagePath, upstreamPath, output, ...args] = process.argv.slice(2);
const options = new Map();
for (let i=0;i<args.length;i+=2) {
  const [key,value]=args.slice(i,i+2);
  if (!["--vendor","--model","--manufacturer","--profiles","--coverage-baseline","--catalog-report","--changed-from-report"].includes(key) || !value || value.startsWith("--") || options.has(key))
    throw new Error(`Invalid parity option ${key}`);
  options.set(key,value);
}
const vendor=options.get("--vendor");
const modelFilter=options.get("--model");
const manufacturerFilter=options.get("--manufacturer");
const profilesPath=options.get("--profiles");
const changesPath=options.get("--changed-from-report");
const focused=Boolean(modelFilter || manufacturerFilter || profilesPath || changesPath);
const coverageBaseline=options.get("--coverage-baseline");
if (!packagePath || !upstreamPath || !output || coverageBaseline && (focused || vendor && vendor!=="Tuya") ||
    changesPath && (profilesPath || options.has("--catalog-report")))
  throw new Error("usage: parity.mjs <device-catalog.zpc> <built upstream checkout> <output directory> [--vendor <vendor>] [--model <model>] [--manufacturer <manufacturer>] [--profiles <fingerprints.json>] [--coverage-baseline <parity.json>] [--catalog-report <report.json> | --changed-from-report <report.json>]");

// Probe both handlers, including the one masked by the first-match lookup.
// Never dispatch an undocumented indicator command to a real device.
async function backlightRoutes(mapped,tuya,registry) {
  const writers=mapped.toZigbee.filter(c=>c.key?.includes("backlight_mode"));
  if (writers.length!==2 || writers[0]!==tuya.tz.backlight_indicator_mode_2 ||
      writers[1]!==tuya.tz.backlight_indicator_mode_1) return;
  const attrs=registry.genOnOff?.attributes;
  if (attrs?.tuyaBacklightSwitch?.ID!==0x5000 || attrs?.tuyaBacklightMode?.ID!==0x8001) return;
  const probes=[];
  for (const writer of writers) {
    const calls=[];
    const endpoint={
      read(cluster,keys){calls.push(["read",cluster,keys]);},
      write(cluster,data){calls.push(["write",cluster,data]);},
    };
    const key="backlight_mode";
    await writer.convertGet(endpoint,key,{mapped});
    await writer.convertSet(endpoint,key,"OFF",{mapped});
    let rejected=false;
    try { await writer.convertSet(endpoint,key,"ON",{mapped}); }
    catch (error) {
      if (!error.message.includes("not found in")) return;
      rejected=true;
    }
    probes.push({index:mapped.toZigbee.indexOf(writer),calls,rejected});
  }
  return probes;
}

// Run the individual callbacks too: the upstream wrapper catches expose
// exceptions and can otherwise silently omit a manufacturer's options.
async function switchFingerprintProof(reference,native,primary,alternate,local) {
  const variants=new Map();
  const inching=primary.mapped.fromZigbee.some(f=>f.cluster==="manuSpecificTuya4");
  try {
    for (const {mapped,adapter,endpointMap,schema} of [primary,alternate]) {
      const raw=await reference.findDefinition(adapter);
      const actions=raw?.exposes ?? [];
      if (!Array.isArray(actions) || raw?.exposes && (!native.features.some(f=>f.source.tuya_scene) ||
          actions.length!==1 || actions[0].property!=="action" || actions[0].access!==1)) return;
      const list=[...actions,...(raw?.extend??[]).flatMap(e=>e.exposes??[])];
      if (!list?.some(e=>typeof e==="function") || !raw.fingerprint?.length) return;
      const names=new Set(raw.fingerprint.filter(fp=>fp.modelID===native.model).map(fp=>fp.manufacturerName));
      if (!names.has(native.manufacturer) || names.has(undefined)) return;
      const comparison=compareExposes(schema,local);
      if (comparison.matching.length!==comparison.total ||
          comparison.duplicates.zhub.length || comparison.duplicates.zigbee2mqtt.length) return;
      // Only accept additional read-only mirrors of the exact memory enum.
      // sceneStateProof separately requires every byte on every endpoint.
      if (comparison.additional.length) {
        const memory=comparison.matching.find(({feature:f})=>!f.endpoint &&
          ["power_on_behavior","power_outage_memory"].includes(f.mqtt_property))?.feature;
        if (!memory || memory.type!=="enum" || memory.access!==7 ||
            comparison.additional.length!==native.tuya_switch_channels-1) return;
        for (let ep=2;ep<=native.tuya_switch_channels;ep++) {
          const endpoint="l"+ep;
          const mirror=comparison.additional.find(({feature:f})=>f.endpoint===endpoint)?.feature;
          if (!isDeepStrictEqual(mirror,{...memory,endpoint,endpoint_id:ep,access:1,
              mqtt_property:memory.mqtt_property+"_"+endpoint})) return;
        }
      }
      for (const manufacturerName of [...names,"_Zhub_unlisted_fingerprint"]) {
        const reads=new Set();
        const probe=new Proxy({manufacturerName,modelID:native.model},{
          get(target,key){reads.add(key);return target[key];},
          has(target,key){reads.add(key);return key in target;}
        });
        const exposed=list.flatMap(item=>typeof item==="function"?item(probe,{}):[item]);
        if (!reads.has("manufacturerName")) return;
        if (inching) {
          if (adapter.modelID!==native.model || reads.size!==3 || !reads.has("modelID") || !reads.has("isDummyDevice")) return;
          // A dummy has no modelID. Check its own resolved schema, then
          // isolate the model-dependent inching branch of other fingerprints.
          const dummyDevice={manufacturerName,isDummyDevice:true};
          const dummy=list.flatMap(item=>typeof item==="function"?item(dummyDevice,{}):[item]);
          const dummyFields=normalizeExposes(dummy,endpointMap).features;
          if (!isDeepStrictEqual(dummyFields,normalizeExposes(mapped.exposes(dummyDevice,{}),endpointMap).features)) return;
          const realFields=normalizeExposes(exposed,endpointMap).features;
          if (!isDeepStrictEqual(dummyFields,realFields)) {
            if (manufacturerName===native.manufacturer || !names.has(manufacturerName)) return;
            const added=exposed.filter(item=>item.property==="inching_control_set");
            if (added.length!==1 || dummy.some(item=>item.property==="inching_control_set") ||
                !isDeepStrictEqual(dummyFields,normalizeExposes(exposed.filter(item=>item!==added[0]),endpointMap).features)) return;
          }
        } else if (reads.size!==1) return;
        const expected=normalizeExposes(exposed,endpointMap).features;
        const actual=normalizeExposes(mapped.exposes({...adapter,manufacturerName},{}),endpointMap).features;
        if (!isDeepStrictEqual(actual,expected) ||
            manufacturerName===native.manufacturer && !isDeepStrictEqual(schema.features,actual) ||
            variants.has(manufacturerName) && !isDeepStrictEqual(variants.get(manufacturerName),actual)) return;
        variants.set(manufacturerName,actual);
      }
    }
  } catch { return; }
  return {scope:"tuya_fingerprint_expose_predicate",manufacturer_branches:[...variants.keys()],
    device_types:[primary.deviceType,alternate.deviceType],hidden_features:[],inputs:inching?["manufacturerName","modelID","isDummyDevice"]:["manufacturerName"]};
}

async function verifyFingerprintExposes(reference, native, primary, alternate, local) {
  if (!native.manufacturer || typeof primary.mapped.exposes!=="function" ||
      typeof alternate.mapped?.exposes!=="function") return;
  const hidden = new Map();
  const branches = new Set();
  try {
    for (const {mapped, adapter, endpointMap, schema} of [primary, alternate]) {
      const definition = await reference.findDefinition(adapter);
      if (typeof definition?.exposes !== "function") return;
      const source = ts.createSourceFile("exposes.ts", `const expose = (${definition.exposes.toString()});`,
        ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
      if (source.parseDiagnostics.length || source.statements.length!==1 ||
          !ts.isVariableStatement(source.statements[0])) return;
      const node = source.statements[0].declarationList.declarations[0]?.initializer;
      if (!node || !ts.isParenthesizedExpression(node)) return;
      const manufacturers = new Set();
      const selected = fingerprintExposes(node.expression,native.manufacturer,manufacturers);
      const comparison = compareExposes(schema,local);
      if (!manufacturers.size || comparison.matching.length!==comparison.total ||
          comparison.additional.length || comparison.duplicates.zhub.length) return;
      let other = "_Zhub_unlisted_fingerprint";
      while (manufacturers.has(other)) other += "_";
      for (const name of [...manufacturers,other,undefined]) {
        const expected = fingerprintExposes(node.expression,name ?? other)
          .filter(feature=>feature.place!=="hidden").map(feature=>feature.key).sort();
        const actual = normalizeExposes(mapped.exposes(name===undefined ? undefined :
          {...adapter,manufacturerName:name},{}),endpointMap).features;
        if (!isDeepStrictEqual([...actual.values()].map(feature=>feature.mqtt_property).sort(),expected)) return;
        for (const [id, feature] of actual) {
          if (!selected.some(spec=>spec.key===feature.mqtt_property && spec.place==="hidden")) continue;
          if (feature.type!=="enum" || feature.access!==1 || hidden.has(id) && !isDeepStrictEqual(hidden.get(id),feature)) return;
          hidden.set(id, feature);
        }
      }
      if (selected.filter(feature=>feature.place==="hidden").some(feature=>
        !hidden.has(JSON.stringify([null,feature.key])) ||
        !native.features.some(candidate=>candidate.key===feature.key && candidate.access==="read" &&
          candidate.source.kind==="tuya" && candidate.source.dp_type===4))) return;
      for (const name of manufacturers) branches.add(name);
    }
  } catch {
    return;
  }
  return {scope:"tuya_fingerprint_expose_predicate", manufacturer_branches:[...branches],
    device_types:[primary.deviceType,alternate.deviceType], default_verified:true,
    hidden_features:[...hidden]};
}
const {reference,upstream,require,Zcl,provenance,metadata,count,addCustomCluster,readManufacturerCode} = openReference(packagePath,upstreamPath);
const standard = require(join(upstream,"dist/converters/toZigbee.js"));
require("zigbee-herdsman").setLogger({
  debug() {},
  info(message, namespace) { console.info(namespace, message); },
  warning(message, namespace) { console.warn(namespace, message); },
  error(message, namespace) { console.error(namespace, message); },
});
const read = path => JSON.parse(readFileSync(path,"utf8"));
const {version,profiles} = read(join(dirname(packagePath),"catalog.json"));
assert(version === 1 && profiles.length === count, "catalog inventory differs from the package");
assert(pack(profiles,metadata).equals(readFileSync(packagePath)), "catalog JSON does not reproduce the packed artifact");
const catalogReportPath=changesPath ?? options.get("--catalog-report");
const catalogReport=catalogReportPath ? read(catalogReportPath) : null;
if (catalogReport) {
  assert.deepEqual(catalogReport.metadata,metadata,"Compiler report uses another catalog");
  assert.equal(catalogReport.profiles,count,"Compiler report has another profile count");
  const packedIds=new Set(profiles.map(fingerprint));
  assert(Array.isArray(catalogReport.changes?.added) &&
    catalogReport.changes.added.every(profile=>packedIds.has(fingerprint(profile))),
    "Compiler report contains an unknown new fingerprint");
}
if (changesPath) assert(Array.isArray(catalogReport.changes?.changed), "Compiler report lacks changed fingerprints");
const requested = changesPath ? [...catalogReport.changes.added, ...catalogReport.changes.changed]
  .map(({model,manufacturer})=>({model,manufacturer:manufacturer ?? null}))
  : profilesPath ? read(profilesPath) : null;
let requestedIds;
if (profilesPath || changesPath) {
  assert(Array.isArray(requested) && requested.length>0 &&
    requested.every(row=>row && typeof row.model==="string" && row.model.trim() &&
      (row.manufacturer===null || typeof row.manufacturer==="string" && row.manufacturer.trim())),
    "Expected a non-empty list of selected {model, manufacturer} fingerprints");
  requestedIds = new Set(requested.map(fingerprint));
  assert.equal(requestedIds.size,requested.length,"Duplicate fingerprints in --profiles");
}
const selectedProfiles = profiles.filter(profile =>
  (!requestedIds || requestedIds.has(fingerprint(profile))) &&
  (!vendor || (profile.vendor ?? "Tuya") === vendor) &&
  (!modelFilter || profile.model === modelFilter) &&
  (!manufacturerFilter || profile.manufacturer === manufacturerFilter));
if (requestedIds) {
  const selectedIds=new Set((changesPath ? profiles : selectedProfiles).map(fingerprint));
  const missing=[...requestedIds].filter(id=>!selectedIds.has(id));
  assert.equal(missing.length,0,`Fingerprints absent from the catalog or excluded by other filters: ${missing.join(", ")}`);
}
assert(selectedProfiles.length, "No catalog profiles match the selected filters");
console.log(`Auditing ${selectedProfiles.length}/${count} catalog profiles.`);
const coverageReference=coverageBaseline ? read(coverageBaseline) : null;
if (coverageReference) {
  assert.deepEqual(coverageReference.provenance,provenance,"Coverage baseline uses another upstream reference");
  assert(!coverageReference.audit_profile_filter && (!coverageReference.audit_vendor || coverageReference.audit_vendor==="Tuya"),
    "Coverage baseline must include the full Tuya audit");
}
mkdirSync(output,{recursive:true});
const work = mkdtempSync(join(tmpdir(),"zhub-parity-"));
try {
  copyFileSync(packagePath,join(work,"device-catalog.zpc"));
  // Anonymized interview descriptors for simulation. No OTA or physical test credit.
  const observed = new Map(Object.entries({
    "LTA005":{"firmware":"1.163.1","endpoints":[{"id":11,"profile":260,"device_id":268,"in_clusters":[0,3,4,5,6,8,4096,64515,64516,768],"out_clusters":[25]}]},
    "LTA009":{"firmware":"1.163.1","endpoints":[{"id":11,"profile":260,"device_id":268,"in_clusters":[0,3,4,5,6,8,4096,64515,64516,768],"out_clusters":[25]}]},
    "LWA017":{"firmware":"1.163.5","endpoints":[{"id":11,"profile":260,"device_id":257,"in_clusters":[0,3,4,5,6,8,4096,64515,64516],"out_clusters":[25]}]},
    "RDM001":{"firmware":"2.85.5","endpoints":[{"id":1,"profile":260,"device_id":2096,"in_clusters":[0,1,3,64512],"out_clusters":[25,0,3,4,6,8]}]},
    "RDM004":{"firmware":"2.85.1","endpoints":[{"id":1,"profile":260,"device_id":2096,"in_clusters":[0,1,3,64512],"out_clusters":[25,0,3,4,6,8]}]},
    "SNZB-02D":{"firmware":"2.3.0","endpoints":[{"id":1,"profile":260,"device_id":770,"in_clusters":[0,1,3,32,1026,1029,64599,64529],"out_clusters":[25]}]},
    "SNZB-02P":{"firmware":"2.2.0","endpoints":[{"id":1,"profile":260,"device_id":770,"in_clusters":[0,1,3,32,1026,1029,64599,64529],"out_clusters":[25]}]},
    "TRVZB":{"firmware":"1.4.9","endpoints":[{"id":1,"profile":260,"device_id":769,"in_clusters":[0,1,3,6,32,513,64599,64529],"out_clusters":[10,25]}]}
  }));
  // The product-code alias has no interview of its own. Simulate the
  // wall switch output clusters, without assuming a firmware version.
  observed.set("9290030171",{endpoints:observed.get("RDM001").endpoints});
  writeFileSync(join(work,"inventory.json"),JSON.stringify(selectedProfiles.map(({model,manufacturer,extends:extensions})=>
    ({model,manufacturer,extends:extensions,observed:manufacturer==null ? observed.get(model) : undefined}))));
  const inventoryEnv={...process.env,ZHUB_DIFFERENTIAL_DIR:work};
  delete inventoryEnv.ZHUB_PARITY_SCOPED_INVENTORY;
  if (selectedProfiles.length < count) inventoryEnv.ZHUB_PARITY_SCOPED_INVENTORY="1";
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","hub::parity::catalog_inventory",
    "--","--ignored","--exact"],{env:inventoryEnv,stdio:"inherit"});
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","hub::parity::protocol_contracts",
    "--","--ignored","--exact"],{env:{...process.env,ZHUB_DIFFERENTIAL_DIR:work},stdio:"inherit"});
  const nativeProtocol = read(join(work,"protocol.json"));
  const philips = require(join(upstream,"dist/lib/philips.js"));
  const ikea = require(join(upstream,"dist/lib/ikea.js"));
  const tuya = require(join(upstream,"dist/lib/tuya.js"));
  const tuyaScaledConverters = new Map([
    [tuya.valueConverter.countdown, 1],
    [tuya.valueConverter.divideBy10, 10],
    [tuya.valueConverter.divideBy100, 100],
  ]);
  const divideContract = tuya.valueConverterBasic.divideBy(1);
  const tuyaWireMultiplier = converter => {
    if (converter === tuya.valueConverter.raw) return 1;
    if (tuyaScaledConverters.has(converter)) return tuyaScaledConverters.get(converter);
    if (typeof converter?.to !== "function" || typeof converter.from !== "function" ||
        converter.to.toString() !== divideContract.to.toString() || converter.from.toString() !== divideContract.from.toString()) return;
    const multiplier = converter.to(1);
    if (Number.isSafeInteger(multiplier) && multiplier > 0 && converter.from(multiplier) === 1) return multiplier;
  };
  const registered = new Map();
  const device = {addCustomCluster(name,definition) { registered.set(name,definition); }};
  for (const [extend,expected] of [
    [philips.m.light({colorTemp:{range:[153,500]}}),["manuSpecificPhilips2","manuSpecificPhilips3"]],
    [philips.m.onOff(),["manuSpecificPhilips2"]],
  ]) {
    registered.clear();
    for (const handler of extend.onEvent ?? []) await handler({type:"start",data:{device,state:{},options:{}}});
    for (const name of expected) assert(registered.has(name),`Philips startup did not register ${name}`);
    const native = registered.get("manuSpecificPhilips2");
    assert.equal(native.ID,nativeProtocol.philips_effect_cluster);
    assert.equal(native.manufacturerCode,nativeProtocol.philips_manufacturer);
  }
  const ias = Zcl.Utils.getCluster("ssIasZone");
  const frame = (type,command,data,sequence=0,disableDefaultResponse=false) =>
    Zcl.Frame.create(type,Zcl.Direction.CLIENT_TO_SERVER,disableDefaultResponse,undefined,sequence,command,ias,data,{});
  const zclPayload = packet => [...packet.toBuffer().subarray(packet.header.length)];
  assert.deepEqual(nativeProtocol.ias_read,zclPayload(frame(Zcl.FrameType.GLOBAL,"read",
    ["iasCieAddr","zoneState"].map(key=>({attrId:ias.attributes[key].ID})))));
  assert.deepEqual(nativeProtocol.ias_write,zclPayload(frame(Zcl.FrameType.GLOBAL,"write",[
    {attrId:ias.attributes.iasCieAddr.ID,dataType:ias.attributes.iasCieAddr.type,attrData:"0x0102030405060708"},
  ])));
  assert.deepEqual(nativeProtocol.ias_response,[...frame(Zcl.FrameType.SPECIFIC,"enrollRsp",
    {enrollrspcode:0,zoneid:23},14,true).toBuffer()]);
  const tempAttribute = Zcl.Utils.getCluster("lightingColorCtrl").attributes.colorTemperature;
  for (const [raw,valid] of nativeProtocol.color_temperature_reports)
    assert.equal(valid, raw <= tempAttribute.max && !Object.hasOwn(tempAttribute.special ?? {},raw));
  console.log("3 IAS wire contracts and 8 color-temperature values match the independent ZCL model.");
  const inventory = read(join(work,"inventory-results.json"));
  assert.equal(inventory.length, selectedProfiles.length, "missing Rust inventory entries");

  let errors = [];
  reference.setLogger({debug(){},info(){},warning(){},error(message){errors.push(String(message).split("\n")[0]);}});
  async function resolveDefinition(native, deviceType) {
    errors = [];
    const cluster = key=>Zcl.Utils.getCluster(key,undefined,{});
    const adapter = createDevice({...native,deviceType},native.endpoints,{
      supportsInputCluster(key){return this.inputClusters.includes(cluster(key).ID);},
      supportsOutputCluster(key){return this.outputClusters.includes(cluster(key).ID);},
      getInputClusters(){return this.inputClusters.map(cluster);},
      getOutputClusters(){return this.outputClusters.map(cluster);},
      getClusterAttributeValue(){return undefined;},
    });
    try {
      const mapped = await reference.findByDevice(adapter);
      if (!mapped) return {error:"No upstream fingerprint match",deviceType};
      const endpointMap = mapped.endpoint?.(adapter) ?? {};
      const exposes = typeof mapped.exposes === "function" ? mapped.exposes(adapter,{}) : mapped.exposes;
      return {adapter,mapped,schema:normalizeExposes(exposes,endpointMap),endpointMap,deviceType,errors:[...new Set(errors)]};
    } catch (failure) {
      return {error:failure.message,deviceType};
    }
  }

  const otaRows=[];
  const otaManufacturers={SONOFF:Zcl.ManufacturerCode.SHENZHEN_COOLKIT_TECHNOLOGY_CO_LTD,Philips:Zcl.ManufacturerCode.SIGNIFY_NETHERLANDS_B_V,
    IKEA:Zcl.ManufacturerCode.IKEA_OF_SWEDEN,Innr:Zcl.ManufacturerCode.INNR_LIGHTING_BV};
  const philipsLight=philips.m.light().toZigbee.find(converter=>converter.key?.includes("effect_speed"));
  const focus=process.env.ZHUB_PHILIPS_COVERAGE_GROUP;
  if (focus && (!/^[1-9]\d*$/.test(focus) || !process.env.ZHUB_PHILIPS_COVERAGE_BASELINE))
    throw new Error("Staged Philips coverage requires a positive gap count and a parity baseline");
  const prior=focus ? read(process.env.ZHUB_PHILIPS_COVERAGE_BASELINE) : null;
  if (prior) assert.equal(prior.catalog_version,metadata.version,"Staged baseline uses another catalog");
  const focusModels=prior && new Set(prior.profiles.filter(row=>row.vendor==="Philips" &&
    !row.behavior.intentional_extensions.length && row.behavior.untested.length===Number(focus)).map(fingerprint));
  const registration=philips.m.addManuSpecificPhilips2Cluster().onEvent[0];
  const fromZigbee = require(join(upstream,"dist/converters/fromZigbee.js"));
  const legacyIasOccupancy=fromZigbee.ias_occupancy_alarm_1;
  const compareMeasurements = measurementContracts(fromZigbee);
  if (focusModels) assert(focusModels.size>0,`No Philips profiles with ${focus} open directions`);
  const rows=[], shards=[];
  let legacyIasInterview;
  const metadataByProfile={custom_clusters:{},meter_attributes:{}};
  const generatedCounts={inbound:0,outbound:0};
  let pending={inbound:[],outbound:[],identities:[]};
  function flushCases() {
    const path=join(work,`cases-${shards.length}.json`);
    const {identities,...cases}=pending;
    writeFileSync(path,JSON.stringify(cases));
    shards.push({path,identities,inbound:cases.inbound.length,outbound:cases.outbound.length});
    pending={inbound:[],outbound:[],identities:[]};
  }
  for (const [index, native] of inventory.entries()) {
    const profile = selectedProfiles[index];
    assert.equal(fingerprint(native),fingerprint(profile), "mismatched Rust identity");
    const router = await resolveDefinition(native,"Router");
    const end = await resolveDefinition(native,"EndDevice");
    const options = [router,end].filter(context=>context.mapped);
    if (observed.has(native.model) && native.endpoints[0]?.id===1) options.reverse();
    const primary = options.find(context=>context.mapped.model === profile.name && !context.errors.length) ??
      options.find(context=>!context.errors.length) ?? options[0];
    const alternate = primary === router ? end : router;
    const row = {model:profile.model,manufacturer:profile.manufacturer ?? null,vendor:profile.vendor ?? "Tuya",
      profile_name:profile.name ?? profile.model,source:native.source,exposes:null,setup:null};
    rows.push(row);
    if (!primary) {
      row.resolution_errors = [router.error,end.error];
      continue;
    }
    const {mapped,schema,endpointMap,deviceType} = primary;
    if (profile.extends?.some(ext=>ext.type==="ias_zone" && ext.notification_only && ext.legacy_battery))
      row.legacy_ias_battery=true;
    // findByDevice overlays the recognized white label on the base definition.
    const base=profile.name && mapped.model!==profile.name && mapped.model===alternate.mapped?.model
      ? await reference.findDefinition(primary.adapter) : undefined;
    const whiteLabelMatch=base && base.model===profile.name && base.whiteLabel?.some(label=>
      label.model===mapped.model && label.fingerprint?.some(fp=>fp.modelID===native.model &&
        fp.manufacturerName===native.manufacturer));
    row.reference = {model:mapped.model,vendor:mapped.vendor,device_type:deviceType,endpoint_map:endpointMap};
    // The valve has a display label in the ZPC name field, not a white-label model.
    const valve = profile.vendor==="SONOFF" && profile.model==="TRVZB" && mapped.model===profile.model &&
      profile.name==="Radiator valve" && mapped.vendor===profile.vendor;
    row.context_conflict = !alternate.mapped || mapped.model !== alternate.mapped.model ||
      !isDeepStrictEqual(schema.features,alternate.schema.features) || alternate.errors?.length > 0 ||
      Boolean(profile.name && mapped.model !== profile.name && !whiteLabelMatch && !valve);
    row.dynamic_exposes = typeof mapped.exposes === "function";
    row.resolution_errors = [...new Set([...primary.errors,...(alternate.errors ?? []),...(alternate.error ? [alternate.error] : [])])];
    if (primary.errors.length) continue;
    const localMap = {};
    for (const extension of profile.extends ?? []) {
      if (["relay_bank","remote_on_off"].includes(extension.type)) Object.assign(localMap,extension.endpoints);
    }
    for (const feature of native.features) {
      const id = feature.source.endpoint;
      const name = Object.keys(endpointMap).find(name => feature.key.endsWith("_"+name));
      if (name && id !== undefined && id !== null) localMap[name] ??= id;
    }
    if (row.vendor==="Philips") {
      if (mapped.onEvent) {
        const raw=await reference.findDefinition(primary.adapter);
        row.lifecycle_validation=await philipsLifecycle(raw,mapped,registration,primary.adapter,Zcl,nativeProtocol);
      }
    }
    if (native.features.some(feature=>feature.source.kind==="tuya")) {
      row.tuya_datapoints=true;
      if (native.legacy_tuya_relay) row.legacy_relay_channels=native.features.length;
      if (native.legacy_tuya_sensor) row.legacy_tuya_sensor=true;
      const binaryContracts=tuyaNumericBinaryContracts(mapped,native,tuya);
      if (binaryContracts.length) row.tuya_numeric_binary_contracts=binaryContracts;
    }
    if (native.features.some(f=>f.source.timer_domain))
      row.scene_timers=await sceneTimerContracts(native,mapped,primary.adapter,tuya);
    if (native.inching_channels) row.inching_channels=native.inching_channels;
    if (native.tuya_switch_channels) row.tuya_switch_channels=native.tuya_switch_channels;
    if (row.tuya_datapoints || native.tuya_switch_channels || native.features.some(f=>f.source.tuya_scene)) {
      const lifecycle=await tuyaRegistryContract(reference,primary.adapter,mapped,native,tuya);
      if (lifecycle) row.lifecycle_validation=lifecycle;
    }
    if (mapped.ota && (row.vendor==="Tuya" || Object.hasOwn(otaManufacturers,row.vendor))) otaRows.push({row,mapped,native});
    const localSchema = normalizeExposes(native.exposes,localMap,"zhub");
    row.exposes = compareExposes(schema,localSchema);
    if (row.vendor==="Tuya" && row.dynamic_exposes && !row.context_conflict) {
      const proof= native.tuya_switch_channels || native.inching_channels ? await switchFingerprintProof(reference,native,primary,alternate,localSchema) :
        await verifyFingerprintExposes(reference,native,primary,alternate,localSchema);
      if (proof) row.dynamic_exposes_validation=proof;
    }
    if (native.legacy_tuya_sensor && row.dynamic_exposes && !row.context_conflict) {
      const normalize = data=>normalizeExposes(data,endpointMap).features;
      const defaultFeatures = normalize(mapped.exposes(undefined,{}));
      const otherManufacturer = {...primary.adapter,manufacturerName:"_Zhub_nonmatching_fingerprint"};
      const otherFeatures = normalize(mapped.exposes(otherManufacturer,{}));
      const selected = normalize(mapped.exposes(primary.adapter,{}));
      const baseFeatures = new Map([...selected].filter(([,feature])=>
        !["battery_level","battery_low"].includes(feature.mqtt_property)));
      if (isDeepStrictEqual(selected,schema.features) && isDeepStrictEqual(defaultFeatures,selected) &&
          isDeepStrictEqual(otherFeatures,baseFeatures) && selected.size-baseFeatures.size===2) {
        row.dynamic_exposes_validation={scope:"legacy_tuya_battery_manufacturer_predicate",
          device_types:[primary.deviceType,alternate.deviceType],
          matching_and_default_exposes:selected.size,nonmatching_exposes:otherFeatures.size};
      }
    }
    const referenceSetup = await captureConfigure(mapped,{...native,deviceType},native.endpoints,Zcl,addCustomCluster,readManufacturerCode,false,profile.features);
    if (Object.keys(referenceSetup.customClusters).length)
      metadataByProfile.custom_clusters[fingerprint(native)] = referenceSetup.customClusters;
    const populatedSetup = await captureConfigure(mapped,{...native,deviceType},native.endpoints,Zcl,addCustomCluster,readManufacturerCode,true,profile.features);
    row.setup = compareSetup(referenceSetup,native.configuration,Zcl);
    if (row.legacy_ias_battery && row.vendor==="Tuya" &&
        row.setup.classified_additional.some(item=>item.category==="controller_interview_scope")) {
      // Endpoint IDs are part of the recorded evidence. Cache only identical
      // simulated coordinator/endpoint inputs.
      const endpoint=row.setup.classified_additional.find(item=>item.category==="controller_interview_scope").operation.endpoint;
      legacyIasInterview ??= new Map();
      if (!legacyIasInterview.has(endpoint)) {
        const {Device}=require(join(dirname(require.resolve("zigbee-herdsman")),"controller/model/device.js"));
        legacyIasInterview.set(endpoint,await captureLegacyIasInterview(Device,endpoint));
      }
      const scenarios=legacyIasInterview.get(endpoint);
      row.setup.reference_ias_interview={endpoint,scenarios};
      row.setup.ias_interview_comparison=scenarios.map(({scenario,operations})=>{
        const upstream=operations.map(operation=>operation.kind);
        const local=nativeProtocol.ias_interview.find(test=>test.scenario===scenario);
        return {scenario,upstream,zhub:local?.operations,
          matched:local?.confirmed===true && isDeepStrictEqual(local.operations,upstream)};
      });
      row.setup.ias_interview_timeout=nativeProtocol.ias_interview.find(test=>test.scenario==="never_confirms");
    }
    const populated = compareSetup(populatedSetup,native.configuration,Zcl);
    row.setup.scenarios = {absent:row.setup.status,populated:populated.status};
    if (!isDeepStrictEqual(referenceSetup.operations,populatedSetup.operations) || populated.error !== row.setup.error) {
      row.setup.populated = populated;
    }
    if (populated.status === "different" || row.setup.status === "different") row.setup.status = "different";
    else if (populated.status === "incomplete") row.setup.status = "incomplete";
    const keys = new Set([...schema.features.values()].filter(expose=>expose.path.length===1 && (expose.access&6))
      .flatMap(expose=>[expose.path[0],expose.mqtt_property]));
    row.converters = {
      from:mapped.fromZigbee.map((converter,index)=>({index,cluster:converter.cluster,
        types:Array.isArray(converter.type) ? converter.type : [converter.type]})),
      to:mapped.toZigbee.map((converter,index)=>({index,keys:converter.key??[],get:Boolean(converter.convertGet),
        set:Boolean(converter.convertSet),required:converter.key ? converter.key.some(key=>keys.has(key)) : keys.size>0})),
      on_event:Boolean(mapped.onEvent),ota:Boolean(mapped.ota),configure:Boolean(mapped.configure),
    };
    if (native.tuya_switch_channels===1 && keys.has("backlight_mode") && !keys.has("indicator_mode"))
      row.backlight_routes=await backlightRoutes(mapped,tuya,referenceSetup.customClusters);
    if (profile.extends?.some(ext=>ext.type==="hue_white") && row.vendor==="Philips") {
      row.setup.reporting_comparison=await verifyHueReporting(native,row.setup,require(join(upstream,"dist/lib/reporting.js")),
        Zcl,require("zigbee-herdsman").Zdo);
    }
    if (native.battery_get && row.exposes.different.some(item=>item.expected.mqtt_property==="battery" &&
        item.expected.access===1 && item.actual.access===5)) {
      const cluster=Zcl.Utils.getCluster("genPowerCfg");
      const wire=[...Zcl.Frame.create(0,0,false,undefined,7,"read",cluster,
        [{attrId:cluster.attributes.batteryPercentageRemaining.ID}],{}).toBuffer()];
      row.battery_get_validation={...native.battery_get,verified:isDeepStrictEqual(native.battery_get,
        {endpoint:1,cluster:cluster.ID,wire})};
    }
    if (mapped.model==="929003017102") row.setup.reporting_wire=native.reporting_wire;
    const measurements = compareMeasurements(native,mapped,alternate.mapped);
    if (valve && !row.context_conflict) {
      Object.assign(measurements,thermostatMeasurements(native,mapped,primary.adapter,fromZigbee.thermostat));
      row.setup.reporting_wire=native.reporting_wire;
      const variants=[];
      for (const firmware of ["1.3.9","1.4.0","1.4.9","?"]) {
        const variant=await resolveDefinition({...native,firmware},deviceType);
        const expected=new Map(schema.features);
        if (firmware==="1.3.9" || firmware==="?") expected.delete('[null,"screen_orientation"]');
        const keys=native.features.map(f=>f.key).filter(key=>key!=="screen_orientation" ||
          expected.has('[null,"screen_orientation"]'));
        const rust=native.firmware_checks.find(f=>f.firmware===firmware);
        variants.push({firmware,matched:isDeepStrictEqual(rust?.keys,keys) &&
          variant.mapped?.model===mapped.model && !variant.errors?.length &&
          isDeepStrictEqual(variant.schema?.features,expected)});
      }
      row.firmware_checks=variants;
      if (variants.every(v=>v.matched)) row.dynamic_exposes_validation={scope:"sonoff_screen_firmware",variants};
    }
    if (row.vendor==="SONOFF" && (valve || ["SNZB-02P","SNZB-02D"].includes(row.model)) && !row.context_conflict) {
      if (!valve) row.temperature_units_contract=temperatureUnitsContract(native,mapped,primary.adapter,referenceSetup.customClusters);
      Object.assign(measurements,sonoffMeasurements(native,mapped,primary.adapter,referenceSetup.customClusters,Zcl));
      const raw=await reference.findDefinition(primary.adapter);
      const handlers=[raw?.onEvent,...(raw?.extend??[]).flatMap(e=>e.onEvent??[])].filter(Boolean);
      const registrations=[];
      const probe={...primary.adapter,addCustomCluster(name,c){registrations.push([name,c]);}};
      if (valve) {
        row.lifecycle_validation=await valveLifecycle(mapped,primary.adapter,native,referenceSetup.customClusters,handlers,registration,addCustomCluster);
      } else if (handlers.length===1 && handlers[0].toString()===registration.toString()) {
        for (const type of ["deviceJoined","deviceAnnounce","deviceNetworkAddressChanged","deviceOptionsChanged","deviceInterview","stop"])
          await mapped.onEvent({type,data:{device:probe,state:{},options:{}}});
        const quiet=registrations.length===0;
        await mapped.onEvent({type:"start",data:{device:probe,state:{},options:{}}});
        const [[name,cluster]=[]]=registrations;
        const fields=native.features.filter(f=>f.source.cluster===0xfc11);
        const verified=quiet && registrations.length===1 && cluster?.ID===0xfc11 &&
          isDeepStrictEqual(cluster,referenceSetup.customClusters[name]) &&
          !Object.keys(cluster.commands).length && !Object.keys(cluster.commandsResponse).length &&
          fields.length>0 && fields.length===Object.keys(cluster.attributes).length &&
          fields.every(({source})=>Object.values(cluster.attributes).some(a=>
            a.ID===source.attribute && a.type===source.data_type && a.write===true &&
            (a.manufacturerCode??null)===source.manufacturer && source.endpoint===1));
        row.lifecycle_validation={verified,scope:"sonoff_cluster_registration",name};
      }
    }
    if (Object.keys(measurements).length) row.measurement_contracts = measurements;
    if (!populatedSetup.error && Object.keys(populatedSetup.meterAttributes).length) {
      metadataByProfile.meter_attributes[fingerprint(native)] = populatedSetup.meterAttributes;
    }
    const ikeaLifecycle=await ikeaLifecycleContract(reference,primary.adapter,mapped,ikea,Zcl);
    if (ikeaLifecycle==="empty_cluster_registration")
      row.lifecycle_validation={verified:true,scope:ikeaLifecycle};
    const generated = buildCases(native,mapped,schema,deviceType,Zcl,standard,
      {customClusters:referenceSetup.customClusters,philipsLight,tuyaWireMultiplier,tuyaSigned8Converter:tuya.valueConverter.twosComplement8Bit,legacyIasOccupancy: row.vendor==="Tuya" && row.legacy_ias_battery ? legacyIasOccupancy : undefined,ikeaRestore:ikeaLifecycle==="announce",
        hiddenTuyaFeatures:row.dynamic_exposes_validation?.hidden_features,
        expandPhilips:!focusModels || focusModels.has(fingerprint(native)) || native.model==="Xi InterAct"});
    if (generated.expandedTuya.length) row.coverage_expansion=generated.expandedTuya;
    if (row.lifecycle_validation?.scope==="tuya_dp_announce_query") {
      const endpoint=native.endpoints.find(ep=>ep.in_clusters.includes(0xef00));
      if (endpoint) generated.outbound.push({model:native.model,manufacturer:native.manufacturer,deviceType,
        topology:native.endpoints,endpoint:endpoint.id,clusters:endpoint.in_clusters,catalogAudit:true,generated:true,
        name:`${native.model}/Tuya/deviceAnnounce`,message:{},light:false,tuya_announce:true});
    }
    const snapshot=tuyaSnapshotEndpoint(row.setup);
    const snapshotEndpoint=native.endpoints.find(ep=>ep.id===snapshot && ep.in_clusters.includes(0xef00));
    if (row.lifecycle_validation?.scope==="tuya_dp_registry_only" && snapshotEndpoint) {
      for (const scenario of ["cold","missing","complete"]) generated.outbound.push({
        model:native.model,manufacturer:native.manufacturer,deviceType,topology:native.endpoints,
        endpoint:snapshotEndpoint.id,clusters:snapshotEndpoint.in_clusters,catalogAudit:true,generated:true,
        name:`${native.model}/Tuya/initial-state/${scenario}`,message:{},light:false,tuya_snapshot:scenario,
      });
    }
    const count=generated.inbound.length+generated.outbound.length;
    if (pending.identities.length && pending.inbound.length+pending.outbound.length+count>400_000) flushCases();
    pending.identities.push(fingerprint(native));
    for (const direction of ["inbound","outbound"]) {
      generatedCounts[direction]+=generated[direction].length;
      for (const fixture of generated[direction]) pending[direction].push(fixture);
    }
  }
  if (pending.identities.length || !shards.length) flushCases();
  const otaReportPath=join(work,"differential-ota.json");
  const otaDifferential=fileURLToPath(new URL("./differential-ota.mjs",import.meta.url));
  execFileSync(process.execPath,[otaDifferential,upstreamPath,otaReportPath],{stdio:"inherit"});
  const otaProtocol=read(otaReportPath);
  const protocolVerified=otaProtocol.version===provenance.herdsman && otaProtocol.results.length>0 &&
    otaProtocol.results.every(test=>test.passed===true);
  const protocolByVendor=Object.fromEntries([["SONOFF","SONOFF standard"],["Philips","Signify Hue"],["IKEA","IKEA"],["Innr","Innr"],["Tuya","Tuya soil"]]
    .map(([vendor,label])=>[vendor,protocolVerified && otaProtocol.results.some(test=>test.name===`${label} block size and payload`)]));
  console.log(`Comparing OTA image selection for ${otaRows.length} profiles.`);
  await compareOtaPolicies(otaRows,work,require(join(dirname(require.resolve("zigbee-herdsman")),"controller/model/device.js")).Device,
    protocolByVendor,otaManufacturers);
  const classify = test => {
    if (test.status === "matched" && test.isolated_inching_codec) return "isolated_codec_match";
    if (test.status === "matched") return "strict_match";
    if (test.status === "matched_rejection") return "both_rejected";
    if (test.status === "intentional_extension") return "intentional_extension";
    if (test.functional_equivalence) return "functional_equivalence";
    const diagnosis = test.diagnosis?.category;
    if (diagnosis === "reference_color_sync_error" && test.temperature_domain === "reported_mired")
      return "unverified";
    if (["reference_color_sync_error","reference_publishes_invalid_zcl_sentinel","reference_publishes_out_of_range_battery","reference_rejects_raw_enum","reference_transmits_reserved_color_transition",
        "reference_transmits_invalid_rgb","reference_publishes_invalid_tuya_signed8","reference_publishes_negative_pm25"].includes(diagnosis))
      return "invalid_input";
    if (diagnosis === "reference_color_sync_error_after_transmit" || diagnosis === "reference_advertises_get_without_converter")
      return "upstream_bug";
    return test.status === "different" ? "actual_mismatch" : "unverified";
  };
  console.log(`Compared ${rows.filter(row=>row.exposes).length}/${rows.length} expose schemas. Generated ${generatedCounts.inbound} inbound and ${generatedCounts.outbound} outbound cases.`);
  const differential=fileURLToPath(new URL("./differential.mjs",import.meta.url));
  const results=join(work,"results");
  const directions=["inbound","outbound"];
  const destinations=directions.map(direction=>join(output,`parity-${direction}.json`));
  const totals={inbound:0,outbound:0,matched:0,matched_rejection:0,intentional_extension:0,different:0,unverified:0};
  const categories={}, diagnoses={}, functionalColor={}, temperatureScenarios=new Map(),powerState={},startup={};
  let strictColorExceptions=0;
  const bump=(counts,key)=>{counts[key]=(counts[key]??0)+1;};
  const rowsByIdentity=new Map(rows.map(row=>[fingerprint(row),row]));
  for (const target of destinations) writeFileSync(target,"[");
  let baselineFailed=false;
  let regression={};
  for (const [index,shard] of shards.entries()) {
    const batchLabel = `Parity batch ${index+1}/${shards.length}`;
    const started = Date.now();
    console.log(`${batchLabel} started (${shard.inbound} inbound, ${shard.outbound} outbound).`);
    const directory=index===0 ? results : join(work,`results-${index}`);
    mkdirSync(directory,{recursive:true});
    const input=join(work,"audit-cases.json");
    writeFileSync(input,JSON.stringify({...read(shard.path),...metadataByProfile,
      skipRepresentativeRegression:index>0}));
    rmSync(shard.path);
    const existing=join(directory,"differential.json");
    try {
      execFileSync(process.execPath,[differential,resolve(packagePath),existing,upstreamPath,input],{stdio:"inherit"});
    } catch (error) {
      if (index!==0 || error.status!==1) throw error;
      baselineFailed=true;
    }
    if (index===0) regression={
      inbound:groupByFingerprint(read(existing)),
      outbound:groupByFingerprint(read(join(results,"differential-outbound.json"))),
    };
    const current={};
    for (const [n,direction] of directions.entries()) {
      const bytes=readFileSync(join(directory,`parity-${direction}.json`));
      const part=JSON.parse(bytes);
      assert.equal(part.length,shard[direction],`Incomplete ${direction} shard ${index+1}`);
      current[direction]=groupByFingerprint(part);
      if (part.length) {
        if (totals[direction]) appendFileSync(destinations[n],",");
        appendFileSync(destinations[n],bytes.subarray(1,bytes.lastIndexOf(93)));
      }
      totals[direction]+=part.length;
      for (const test of part) {
        bump(totals,test.status);
        bump(categories,classify(test));
        if (test.diagnosis) bump(diagnoses,test.diagnosis.category);
        if (test.functional_validation) bump(functionalColor,test.functional_validation);
        if (direction==="inbound" && test.diagnosis?.category==="reference_color_sync_error") strictColorExceptions++;
        if (test.temperature_domain) {
          const domain=test.temperature_domain;
          const counts=temperatureScenarios.get(domain)??{domain,total:0,matched:0,different:0,unverified:0};
          counts.total++;
          bump(counts,test.status);
          temperatureScenarios.set(domain,counts);
        }
        if (test.domain==="uint8_complete" && test.feature==="power_on_behavior" &&
            rowsByIdentity.get(fingerprint(test))?.vendor==="Philips") bump(powerState,test.status);
        if (test.domain==="philips_startup") bump(startup,test.status);
      }
    }
    // Keep a profile together across both directions, including stateful case sequences.
    for (const key of shard.identities) {
      const row=rowsByIdentity.get(key);
      const outbound=[...(regression.outbound.get(key)??[]),...(current.outbound.get(key)??[])];
      const lifecycle=ikeaLifecycleResult(outbound);
      if (lifecycle) row.lifecycle_validation=lifecycle;
      if (row.lifecycle_validation?.scope==="tuya_dp_announce_query") {
        const test=outbound.find(test=>test.tuya_announce===true);
        const frame=test?.actual?.frames?.[0];
        row.lifecycle_validation.verified=test?.status==="matched" && test.actual.frames.length===1 &&
          frame.endpoint===test.endpoint && frame.cluster===0xef00 && frame.command===3 &&
          frame.frame_type===1 && frame.manufacturer===null && frame.payload.length===0;
        if (test) row.lifecycle_validation.announce={status:test.status,expected:test.expected,actual:test.actual};
      }
      row.behavior=assessBehavior(row,[...(regression.inbound.get(key)??[]),...(current.inbound.get(key)??[])],outbound);
    }
    if (index>0) rmSync(directory,{recursive:true,force:true});
    console.log(`${batchLabel} finished in ${((Date.now()-started)/1000).toFixed(1)} s.`);
  }
  for (const target of destinations) appendFileSync(target,"]\n");
  for (const direction of directions) assert.equal(totals[direction],generatedCounts[direction],`Incomplete ${direction} audit`);
  for (const row of rows) if (!row.behavior) {
    const key=fingerprint(row);
    row.behavior=assessBehavior(row,regression.inbound.get(key)??[],regression.outbound.get(key)??[]);
  }
  for (const row of rows) for (const gap of row.coverage_expansion ?? []) {
    gap.result=row.behavior.coverage.find(feature=>feature.id===gap.property)?.directions[gap.direction] ??
      {status:"untested"};
  }
  const report={philips_power:{state:powerState,startup},report_version:1,catalog_version:metadata.version,provenance,
    catalog_profile_count:count,...(vendor && {audit_vendor:vendor}),
    ...(focused && {audit_profile_filter:{model:modelFilter,manufacturer:manufacturerFilter,
      fingerprints:requested ? selectedProfiles.map(({model,manufacturer})=>({model,manufacturer:manufacturer ?? null})) : undefined}}),
    temperature_scenarios:[...temperatureScenarios.values()],functional_color:functionalColor,
    strict_color_reference_exceptions:strictColorExceptions,case_totals:totals,
    categories,ota_protocol:otaProtocol,protocol_contracts:nativeProtocol,diagnoses,
    summary:summarize(rows),profiles:rows,limitations:[
      "Synthetic endpoints are inferred from the selected Zhub profile. Actual endpoint descriptors and firmware variants were not read.",
      "Configure matches compare captured operations, not radio timing or verified hardware effects.",
      "Existing regression fixtures remain the catalog-release gate. New parity findings are reported without dropping profiles.",
      "No physical devices were tested.",
    ]};
  if (catalogReport) report.new_tuya_profiles=describeNewTuyaProfiles(rows,catalogReport.changes.added);
  if (coverageReference) {
    report.coverage_comparison=compareExpandedCoverage(coverageReference,report,"Tuya");
    report.newly_fully_supported=report.coverage_comparison.gained;
  }
  for (const file of ["differential.json","differential-outbound.json","coverage.json"])
    copyFileSync(join(results,file),join(output,file));
  writeFileSync(join(output,"parity.json"),JSON.stringify(report)+"\n");
  writeFileSync(join(output,"parity.md"),markdown(report));
  const gaps=converterGaps(report,vendor);
  gaps.other_brands=Object.fromEntries((vendor ? [] : ["IKEA","Innr","Tuya"]).map(brand=>[brand,converterGaps(report,brand)]));
  writeFileSync(join(output,"converter-gaps.json"),JSON.stringify(gaps,null,2)+"\n");
  writeFileSync(join(output,"converter-gaps.md"),[gaps,...Object.values(gaps.other_brands)].map(converterGapMarkdown).join("\n"));
  console.log(`${report.summary.matched_features}/${report.summary.expected_features} Exposes fields match. ${report.summary.fully_supported} profiles satisfy all validation criteria.`);
  if (baselineFailed || report.coverage_comparison?.lost.length) process.exitCode = 1;
} finally {
  rmSync(work,{recursive:true,force:true});
}
