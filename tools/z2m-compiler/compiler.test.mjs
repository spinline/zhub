import { test } from "node:test";
import assert from "node:assert/strict";
import { catalogChanges, compile } from "./compiler.mjs";
import { pack, hashFingerprint } from "./pack.mjs";
import { catalogAudit } from "./audit.mjs";
import { profileDigests, verifyRegression } from "./regression.mjs";

const definitions = text => [{path: "fixture.ts", text}];
const standard = `import * as m from "./modernExtend";
const definitions = [
  {zigbeeModel: ["TEMP"], model: "T", vendor: "Vendor", description: "Temperature", extend: [m.temperature()]},
  {fingerprint: [{modelID:"TEMP",manufacturerName:"other"}], model: "Other", vendor: "Vendor", description: "Humidity", extend: [m.humidity({reporting: {min: 5,max: 9,change: 10}})]},
  {zigbeeModel: ["NATIVE"], model: "N", vendor: "Vendor", description: "Special", configure() {}, extend: [m.temperature()]},
  {zigbeeModel: ["PARTIAL"], model: "P", vendor: "Vendor", description: "Other", extend: [m.temperature(),m.light({color:{vendorUnknown:true}})]},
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
        extend:[white({color:{modes:["xy"],vendorUnknown:true}})]},
    ];
  `);
  const result = compile(inputs, []);
  assert.equal(result.profiles.length, 1);
  assert.equal(result.profiles[0].extends[0].minimum_brightness, 2);
  assert.equal(result.profiles[0].extends[0].effect, true);
  assert.equal(result.profiles[0].extends[0].color_temp.startup, true);
  assert.match(result.definitions[1].reason, /unsupported color option/);
});

test("imports missing physical color limits while rejecting invalid explicit limits", () => {
  const result = compile(definitions(`
    import * as m from "./modernExtend";
    const definitions = [
      {zigbeeModel:["DYNAMIC"], model:"Dynamic", vendor:"Test", description:"Light",
        extend:[m.light({colorTemp:{range:undefined,startup:false}})]},
      {zigbeeModel:["BAD-RANGE"], model:"Bad", vendor:"Test", description:"Light",
        extend:[m.light({colorTemp:{range:[500,150]}})]},
    ];
  `), []);
  assert.equal(result.profiles.length, 1);
  const {min,max,startup} = result.profiles[0].extends[0].color_temp;
  assert.deepEqual([min,max,startup], [undefined,undefined,false]);
  assert.match(result.definitions.find(row=>row.model==="BAD-RANGE").reason, /invalid color temperature range/);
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

test("preserves bounded meter reporting, endpoint names and default-response quirks", () => {
  const result = compile(definitions(`
    import * as m from "./modernExtend";
    const channels = {top:16,bottom:17};
    const defaults = {configureReporting:false};
    const ids = {relay:["R"]};
    function build(options = defaults) {
      return [m.deviceEndpoints({endpoints:channels}),
        m.onOff({...options, endpointNames:["top","bottom"]}), m.skipDefaultResponse()];
    }
    const definitions = [
      {zigbeeModel:ids.relay, model:"Relay", vendor:"Test", description:"Two channels", extend:build()},
      {zigbeeModel:["M"], model:"Meter", vendor:"Test", description:"Meter",
        extend:[m.electricityMeter({cluster:"electrical",voltage:false,power:{divisor:10}})]},
      {zigbeeModel:["C"], model:"Control", vendor:"Test", description:"Remote",
        extend:[m.deviceEndpoints({endpoints:channels}),m.commandsOnOff({endpointNames:["top","bottom"],commands:["off"]})]},
      {zigbeeModel:["UNKNOWN"], model:"Unknown", vendor:"Test", description:"Unknown relay",
        extend:[m.deviceEndpoints({endpoints:channels}),m.onOff({endpointNames:["invalid"]})]},
    ];
  `), []);
  assert.equal(result.profiles.length, 3);
  assert.equal(result.profiles[0].skip_default_response, true);
  assert.deepEqual(result.profiles[0].extends[0].endpoints, {top:16,bottom:17});
  assert.equal(result.profiles[0].extends[0].report, undefined);
  const [power,current] = result.profiles[1].extends[0].measurements;
  assert.deepEqual(power.fixed, {multiplier:1,divisor:10});
  assert.equal(power.scaled_report_change, 5);
  assert.equal(current.scaled_report_change, 0.05);
  assert.deepEqual(result.profiles[2].extends[0], {type:"remote_on_off",commands:["off"],bind:true,endpoints:{top:16,bottom:17}});
  assert.match(result.definitions[3].reason, /known endpoint names/);
});

test("white labels change display metadata only for matching hardware identities", () => {
  const input = definitions(`
    import * as m from "./modernExtend";
    const definitions = [
      {fingerprint:[{modelID:"SHARED",manufacturerName:"A"},{modelID:"SHARED",manufacturerName:"B"}],
        model:"Base",vendor:"Base Vendor",description:"Original",extend:[m.onOff()],
        whiteLabel:[{model:"Docs"},{model:"Renamed",vendor:"Reseller",fingerprint:[{modelID:"SHARED",manufacturerName:"A"}]}]},
      {zigbeeModel:["UNSPLIT"],model:"Generic",vendor:"Vendor",description:"Generic relay",extend:[m.onOff()],
        whiteLabel:[{model:"Specific",fingerprint:[{modelID:"UNSPLIT",manufacturerName:"A"}]}]},
    ];
  `);
  const result = compile(input, []);
  assert.deepEqual(result.profiles.map(({model,manufacturer,name,vendor})=>[model,manufacturer,name,vendor]), [
    ["SHARED","A","Renamed","Reseller"], ["SHARED","B","Base","Base Vendor"],
  ]);
  assert.match(result.definitions[2].reason,/split a model-only fingerprint/);
});

test("compiles standard OTA policy and withholds custom providers", () => {
  const source = definitions(`
    import * as m from "./modernExtend";
    const definitions = [
      {zigbeeModel:["OTA-TOP"],model:"Top",vendor:"Test",description:"OTA",ota:true,extend:[m.onOff()]},
      {zigbeeModel:["OTA-INLINE"],model:"Inline",vendor:"Test",description:"OTA",extend:[m.light({ota:true})]},
      {zigbeeModel:["OTA-FALSE"],model:"Disabled",vendor:"Test",description:"OTA",extend:[m.onOff({ota:false})]},
      {zigbeeModel:["OTA-CUSTOM"],model:"Custom",vendor:"Test",description:"OTA",ota:{foo:42},extend:[m.onOff()]},
    ];
  `);
  const result = compile(source, []);
  assert.deepEqual(result.profiles.map(p=>[p.model,p.ota]), [["OTA-TOP",true],["OTA-INLINE",true],["OTA-FALSE",false]]);
  assert.match(result.definitions[3].reason,/custom OTA/);
});

test("imports Philips plugs and withholds incomplete vendor-specific light wrappers", () => {
  const result = compile(definitions(`
    import * as p from "../lib/philips";
    import {ikeaLight as tradfri} from "../lib/ikea";
    const definitions = [
      {zigbeeModel:["PLUG"], model:"Plug", vendor:"Philips", description:"Plug", extend:[p.m.onOff()]},
      {zigbeeModel:["HUE-GRADIENT"], model:"Gradient", vendor:"Philips", description:"Gradient",
        extend:[p.m.light({gradient:true,color:true})]},
      {zigbeeModel:["HUE-PLAIN"], model:"White", vendor:"Philips", description:"Hue White", extend:[p.m.light()]},
      {zigbeeModel:["HUE"], model:"Hue", vendor:"Philips", description:"Hue", extend:[p.m.light({gradient:{extraEffects:["unknown"]}})]},
      {zigbeeModel:["IKEA"], model:"IKEA", vendor:"IKEA", description:"IKEA", extend:[tradfri({colorTemp:{range:[250,454],viaColor:true}})]},
    ];
  `), []);
  assert.deepEqual(result.profiles.map(profile=>[profile.model,profile.ota]), [["PLUG",true],["HUE-GRADIENT",true],["HUE-PLAIN",true]]);
  assert.match(result.definitions[3].reason, /Philips gradient wrapper/);
  assert.match(result.definitions[4].reason, /invalid IKEA viaColor configuration/);
});


test("audits later blockers without admitting a partial profile", () => {
  const source = definitions(`
    import * as m from "./modernExtend";
    const definitions = [
      {zigbeeModel:["A","A-variant"], model:"A", vendor:"Test", description:"Test",
       extend:[m.commandsLevelCtrl(),m.windowCovering({controls:["lift"]})]},
      {zigbeeModel:["B"], model:"B", vendor:"Test", description:"Test",
       extend:[m.commandsLevelCtrl()]},
      {zigbeeModel:["C"], model:"C", vendor:"Test", description:"Test", extend:[m.temperature()]},
    ];
  `);
  const normal = compile(source, []);
  const diagnostic = compile(source, [], {audit:true});
  assert.deepEqual(diagnostic.profiles, normal.profiles);
  const report = catalogAudit(diagnostic, "test", 0);
  assert.equal(report.blocked_fingerprints, 3);
  const level = report.blockers.find(issue => issue.component === "commandsLevelCtrl");
  assert.equal(level.blocked_fingerprints, 3);
  assert.equal(level.sole_converter_blocker, 1);
  assert.equal(report.blockers.find(issue => issue.component === "windowCovering").blocked_fingerprints, 2);
});

test("profile regression guard detects missing and changed fingerprints", () => {
  const first = {model:"A", features:[{key:"on", writable:true}]};
  const second = {model:"A", manufacturer:"vendor", features:[{key:"temperature"}]};
  const catalog = {version:1, profiles:[first,second]};
  const baseline = {version:1, upstream:"a".repeat(40), count:2, profiles:profileDigests(catalog)};
  const reordered = {features:[{writable:true,key:"on"}],model:"A"};
  assert.deepEqual(verifyRegression(baseline, {version:1,profiles:[second,reordered,{model:"B"}]}),
    {protected:2,removed:[],changed:[]});
  assert.deepEqual(verifyRegression(baseline, {version:1,profiles:[{...first,features:[]}]}),
    {protected:2,removed:['["A","vendor"]'],changed:['["A",null]']});
});

test("compiles legacy IAS converters only with verified imports and supported setup", () => {
  const source = `
    import {ias_contact_alarm_1 as contact, battery} from "../converters/fromZigbee";
    import * as fz from "../converters/fromZigbee";
    import * as exposes from "../lib/exposes";
    const e = exposes.presets;
    const definitions = [
      {zigbeeModel:["DOOR"],model:"D",vendor:"V",description:"Contact",fromZigbee:[contact,battery],toZigbee:[],
        exposes:[e.contact(),e.battery()]},
      {zigbeeModel:["SMOKE"],model:"S",vendor:"V",description:"Smoke",fromZigbee:[fz.ias_smoke_alarm_1],
        exposes:[e.smoke()]},
      {zigbeeModel:["SETUP"],model:"C",vendor:"V",description:"Setup",fromZigbee:[contact],exposes:[e.contact()],configure(){}},
      {zigbeeModel:["WRITES"],model:"W",vendor:"V",description:"Writes",fromZigbee:[contact],exposes:[e.contact()],toZigbee:[custom]},
      {zigbeeModel:["CUSTOM"],model:"X",vendor:"V",description:"Other",fromZigbee:[custom.ias_contact_alarm_1],exposes:[e.contact()]},
      {zigbeeModel:["EXPOSE"],model:"E",vendor:"V",description:"Expose",fromZigbee:[contact],exposes:[e.contact(),e.temperature()]},
    ];`;
  const {profiles} = compile(definitions(source), []);
  assert.deepEqual(profiles.map(p=>p.model), ["DOOR","SMOKE"]);
  assert.deepEqual(profiles[0].extends[0], {type:"ias_zone",zone_type:"contact",flags:["alarm_1","tamper","battery_low"],
    hidden_flags:["tamper","battery_low"],notification_only:true,legacy_battery:{percentage:true,voltage:false}});
  assert.equal(profiles[1].extends[0].notification_only, undefined);
  assert(profiles[1].extends[0].flags.includes("battery_defect"));
});

test("imports standard Tuya measurement reports and rejects custom converter behavior", () => {
  const source = `
    import * as fz from "../converters/fromZigbee";
    import {presets as e} from "../lib/exposes";
    const definitions = [
      {zigbeeModel:["SENSOR"],model:"S",vendor:"Tuya",description:"Measurements",
        fromZigbee:[fz.temperature,fz.humidity,fz.battery],
        exposes:[e.temperature(),e.humidity(),e.battery(),e.battery_voltage()]},
      {zigbeeModel:["CUSTOM"],model:"C",vendor:"Tuya",description:"Custom humidity",
        fromZigbee:[fz.temperature,custom.humidity],exposes:[e.temperature(),e.humidity()]},
    ];`;
  const {profiles} = compile(definitions(source), []);
  assert.deepEqual(profiles.map(profile=>profile.model), ["SENSOR"]);
  assert(profiles[0].features.every(feature=>feature.zcl.report_only));
  assert.deepEqual(profiles[0].features.find(feature=>feature.key==="humidity").kind.operations[0],
    {op:"require_range", min:0, max:10000});
  assert.equal(profiles[0].features.find(feature=>feature.key==="battery_low").kind.mask, 0x00f03c0f);
});

test("SONOFF reads the custom cluster, calibration encoding and text from upstream", () => {
  const source = `
    import {Zcl} from "zigbee-herdsman";
    import * as m from "../lib/modernExtend";
    const definitions = [{
      zigbeeModel:["TEST-SENSOR"], model:"sensor",vendor:"SONOFF",description:"Sensor",ota:true,
      extend:[
        m.deviceAddCustomCluster("customSonoffSnzb02p",{
          name:"customSonoffSnzb02p",ID:0xfc11,attributes:{
            calibration:{name:"calibration",ID:0x2009,type:Zcl.DataType.INT16,write:true}
          },commands:{},commandsResponse:{}
        }),
        m.temperature(),m.humidity(),m.battery(),m.bindCluster({cluster:"genPollCtrl",clusterType:"input"}),
        m.numeric({name:"temperature_calibration",attribute:"calibration",cluster:"customSonoffSnzb02p",
          valueMin:-2,valueMax:2,valueStep:0.1,unit:"°C",scale:10,description:"Offset " + "in degrees"})
      ]
    }];`;
  const convert = text => compile(definitions(text),[]).profiles;
  const field = convert(source)[0].features.at(-1);
  assert.deepEqual(field.zcl,{cluster:0xfc11,attribute:0x2009,data_type:0x29});
  assert.equal(field.kind.divisor,10);
  assert.equal(field.description,"Offset in degrees");
  const changed=convert(source.replace("0x2009","0x2020").replace("scale:10","scale:100"))[0].features.at(-1);
  assert.equal(changed.zcl.attribute,0x2020);
  assert.equal(changed.kind.divisor,100);
  for (const mutation of ["write:false","write:true, manufacturerCode:0x1234"])
    assert.equal(convert(source.replace("write:true",mutation)).length,0);
  assert.equal(convert(source.replace("scale:10","scale:10, fzConvert: unknown")).length,0);
  assert.equal(convert(source.replace("m.battery(),","")).length,0);
});

test("Hue compatibility reads the physical range and rejects unimplemented changes", () => {
  const source = `
    import * as philips from "../lib/philips";
    import * as m from "../lib/modernExtend";
    const definitions=[{zigbeeModel:["LTA009"],model:"bulb",vendor:"Philips",description:"Updated lamp",
      extend:[philips.m.light({colorTemp:{range:[153,454]}}),m.identify()]}];`;
  const convert=text=>compile(definitions(text),[]).profiles;
  assert.equal(convert(source)[0].description,"Updated lamp");
  assert.equal(convert(source.replace("153","222"))[0].extends[0].color_temp_min,222);
  assert.equal(convert(source.replace("454","500")).length,0);
  assert.equal(convert(source.replace("m.identify()","m.battery()")).length,0);
});

test("Tuya fingerprint spreads respect both identifiers and preserve the exact setup policy",()=>{
  const source=`const devices=[{
    fingerprint:[...tuya.fingerprint("TS0001",["_A","_B"]),...tuya.fingerprint("TS000F",["_A"])],
    vendor:"Tuya",model:"Relay",description:"Relay",
    extend:[tuya.modernExtend.tuyaBase(),tuya.modernExtend.tuyaOnOff({
      switchType:true,onOffCountdown:true,inchingSwitch:(m,id)=>m==="_A" && id==="TS0001"
    }),tuya.clusters.addTuyaCommonPrivateCluster()],
    configure:async(device,coordinatorEndpoint)=>{
      await tuya.configureMagicPacket(device,coordinatorEndpoint);
      const endpoint=device.getEndpoint(1);
      await reporting.bind(endpoint,coordinatorEndpoint,["genOnOff"]);
      await reporting.onOff(endpoint);
    }}];`;
  const parse=text=>compile(definitions(text),[]).profiles;
  const profiles=parse(source);
  assert.deepEqual(profiles.map(p=>[p.model,p.manufacturer]),[["TS0001","_B"],["TS000F","_A"]]);
  for (const p of profiles) {
    assert.equal(p.tuya_inching_reports,true);
    assert.deepEqual(p.extends[0].report,{min:0,max:3600,change:0});
  }
  for(const bad of [source.replace('["_A","_B"]','unknown'),source.replace('...tuya.fingerprint','...other.fingerprint'),
    source.replace('id===','unknown==='),source.replace('reporting.onOff','other.onOff')]) assert.deepEqual(parse(bad),[]);
  const startup=source.replace(/switchType:true,.*TS0001"/,'indicatorMode:true')
    .replace(/await reporting.bind[^;]+;\s+await reporting.onOff\(endpoint\);/,
      'await endpoint.read<"genOnOff",tuya.TuyaGenOnOff>("genOnOff",["onOff","moesStartUpOnOff"]);');
  assert.equal(parse(startup).length,3);
  for(const p of parse(startup)) {
    assert.equal(p.tuya_startup_read,true);
    assert.equal(p.extends[0].report,undefined);
  }
  assert.deepEqual(parse(startup.replace('"moesStartUpOnOff"','"other"')),[]);
});
