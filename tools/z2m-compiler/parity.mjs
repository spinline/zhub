import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";
import { isDeepStrictEqual } from "node:util";
import { createDevice, fingerprint, openReference } from "./reference-context.mjs";
import { pack } from "./pack.mjs";
import { compareExposes, normalizeExposes } from "./parity-schema.mjs";
import { captureConfigure, compareSetup } from "./parity-setup.mjs";
import { buildCases } from "./parity-cases.mjs";
import { assessBehavior, groupByFingerprint, markdown, summarize } from "./parity-report.mjs";

const [packagePath, upstreamPath, output] = process.argv.slice(2);
if (!packagePath || !upstreamPath || !output)
  throw new Error("usage: parity.mjs <device-catalog.zpc> <built upstream checkout> <output directory>");
const {reference,upstream,require,Zcl,provenance,metadata,count,addCustomCluster,readManufacturerCode} = openReference(packagePath,upstreamPath);
const standard = require(join(upstream,"dist/converters/toZigbee.js"));
const read = path => JSON.parse(readFileSync(path,"utf8"));
const {version,profiles} = read(join(dirname(packagePath),"catalog.json"));
assert(version === 1 && profiles.length === count, "catalog inventory differs from the package");
assert(pack(profiles,metadata).equals(readFileSync(packagePath)), "catalog JSON does not reproduce the packed artifact");
mkdirSync(output,{recursive:true});
const work = mkdtempSync(join(tmpdir(),"zhub-parity-"));
try {
  copyFileSync(packagePath,join(work,"device-catalog.zpc"));
  writeFileSync(join(work,"inventory.json"),JSON.stringify(profiles.map(({model,manufacturer,extends:extensions})=>
    ({model,manufacturer,extends:extensions}))));
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","hub::parity::catalog_inventory",
    "--","--ignored","--exact"],{env:{...process.env,ZHUB_DIFFERENTIAL_DIR:work},stdio:"inherit"});
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","hub::parity::protocol_contracts",
    "--","--ignored","--exact"],{env:{...process.env,ZHUB_DIFFERENTIAL_DIR:work},stdio:"inherit"});
  const nativeProtocol = read(join(work,"protocol.json"));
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
  assert.equal(inventory.length, profiles.length, "missing Rust inventory entries");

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
      return {mapped,schema:normalizeExposes(exposes,endpointMap),endpointMap,deviceType,errors:[...new Set(errors)]};
    } catch (failure) {
      return {error:failure.message,deviceType};
    }
  }

  const rows = [], cases = {inbound:[],outbound:[],custom_clusters:{},meter_attributes:{}};
  for (const [index, native] of inventory.entries()) {
    const profile = profiles[index];
    assert.equal(fingerprint(native),fingerprint(profile), "mismatched Rust identity");
    const router = await resolveDefinition(native,"Router");
    const end = await resolveDefinition(native,"EndDevice");
    const options = [router,end].filter(context=>context.mapped);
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
    row.reference = {model:mapped.model,vendor:mapped.vendor,device_type:deviceType,endpoint_map:endpointMap};
    row.context_conflict = !alternate.mapped || mapped.model !== alternate.mapped.model ||
      !isDeepStrictEqual(schema.features,alternate.schema.features) || alternate.errors?.length > 0 ||
      Boolean(profile.name && mapped.model !== profile.name);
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
    row.exposes = compareExposes(schema,normalizeExposes(native.exposes,localMap,"zhub"));
    const referenceSetup = await captureConfigure(mapped,{...native,deviceType},native.endpoints,Zcl,addCustomCluster,readManufacturerCode,false,profile.features);
    if (Object.keys(referenceSetup.customClusters).length)
      cases.custom_clusters[fingerprint(native)] = referenceSetup.customClusters;
    const populatedSetup = await captureConfigure(mapped,{...native,deviceType},native.endpoints,Zcl,addCustomCluster,readManufacturerCode,true,profile.features);
    row.setup = compareSetup(referenceSetup,native.configuration,Zcl);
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
    if (!populatedSetup.error && Object.keys(populatedSetup.meterAttributes).length) {
      cases.meter_attributes[fingerprint(native)] = populatedSetup.meterAttributes;
    }
    const generated = buildCases(native,mapped,schema,deviceType,Zcl,standard);
    for (const direction of ["inbound","outbound"]) {
      for (const fixture of generated[direction]) cases[direction].push(fixture);
    }
  }
  const input = join(work,"audit-cases.json");
  writeFileSync(input,JSON.stringify(cases));
  console.log(`Compared ${rows.filter(row=>row.exposes).length}/${rows.length} expose schemas. Generated ${cases.inbound.length} inbound and ${cases.outbound.length} outbound cases.`);
  const differential = fileURLToPath(new URL("./differential.mjs",import.meta.url));
  const results = join(work,"results");
  mkdirSync(results);
  const existing = join(results,"differential.json");
  // A baseline failure remains fatal to CI, but keep its parity report for diagnosis.
  let baselineFailed = false;
  try {
    execFileSync(process.execPath,[differential,resolve(packagePath),existing,upstreamPath,input],{stdio:"inherit"});
  } catch (error) {
    if (error.status !== 1) throw error;
    baselineFailed = true;
  }
  const inbound = read(join(results,"parity-inbound.json"));
  const outbound = read(join(results,"parity-outbound.json"));
  assert.equal(inbound.length,cases.inbound.length,"incomplete inbound audit");
  assert.equal(outbound.length,cases.outbound.length,"incomplete outbound audit");
  const byInbound = groupByFingerprint([...read(existing),...inbound]);
  const byOutbound = groupByFingerprint([...read(join(results,"differential-outbound.json")),...outbound]);
  for (const row of rows)
    row.behavior = assessBehavior(row,byInbound.get(fingerprint(row)) ?? [],byOutbound.get(fingerprint(row)) ?? []);
  const tests = [...inbound,...outbound];
  const classify = test => {
    if (test.status === "matched") return "strict_match";
    if (test.status === "matched_rejection") return "both_rejected";
    if (test.status === "intentional_extension") return "intentional_extension";
    const diagnosis = test.diagnosis?.category;
    if (["reference_color_sync_error","reference_publishes_invalid_zcl_sentinel","reference_rejects_raw_enum"].includes(diagnosis))
      return "invalid_input";
    if (diagnosis === "reference_color_sync_error_after_transmit" || diagnosis === "reference_advertises_get_without_converter")
      return "upstream_bug";
    return test.status === "different" ? "actual_mismatch" : "unverified";
  };
  const categories = Object.fromEntries(Object.entries(Object.groupBy(tests,classify)).map(([key,rows])=>[key,rows.length]));
  const functionalColor = Object.groupBy(inbound.filter(test=>test.functional_validation),test=>test.functional_validation);
  const report = {report_version:1,catalog_version:metadata.version,provenance,
    functional_color:Object.fromEntries(Object.entries(functionalColor).map(([key, tests])=>[key,tests.length])),
    strict_color_reference_exceptions:inbound.filter(test=>test.diagnosis?.category==="reference_color_sync_error").length,
    case_totals:{inbound:inbound.length,outbound:outbound.length,
      matched:tests.filter(test=>test.status==="matched").length,
      matched_rejection:tests.filter(test=>test.status==="matched_rejection").length,
      intentional_extension:tests.filter(test=>test.status==="intentional_extension").length,different:tests.filter(test=>test.status==="different").length,
      unverified:tests.filter(test=>test.status==="unverified").length},
    categories, protocol_contracts:nativeProtocol, diagnoses:Object.fromEntries(Object.entries(Object.groupBy(tests.filter(test=>test.diagnosis),test=>test.diagnosis.category))
      .map(([category,cases])=>[category,cases.length])),
    summary:summarize(rows),profiles:rows,limitations:[
      "Synthetic endpoints are inferred from the selected Zhub profile. Actual endpoint descriptors and firmware variants were not read.",
      "Configure matches compare captured operations, not radio timing or verified hardware effects.",
      "Existing regression fixtures remain the catalog-release gate. New parity findings are reported without dropping profiles.",
      "No physical devices were tested.",
    ]};
  for (const file of ["differential.json","differential-outbound.json","coverage.json","parity-inbound.json","parity-outbound.json"])
    copyFileSync(join(results,file),join(output,file));
  writeFileSync(join(output,"parity.json"),JSON.stringify(report)+"\n");
  writeFileSync(join(output,"parity.md"),markdown(report));
  console.log(`${report.summary.matched_features}/${report.summary.expected_features} Exposes fields match. ${report.summary.fully_supported} profiles satisfy all validation criteria.`);
  if (baselineFailed) process.exitCode = 1;
} finally {
  rmSync(work,{recursive:true,force:true});
}
