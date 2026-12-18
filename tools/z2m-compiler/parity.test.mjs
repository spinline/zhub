import { tuyaReportTypes, tuyaRawIntegerWrites, tuyaSteppedWrites } from "./parity-cases.mjs";
import { hueAvailabilityVerified, compareSetup } from "./parity-setup.mjs";
import assert from "node:assert/strict";
import { test } from "node:test";
import { normalizeExposes, compareExposes } from "./parity-schema.mjs";
import { inactiveInchingProof, shadowedBacklight, sceneStateProof, timerWireProof, legacyToggleProof, tuyaStateProof, valveStateContract, batteryAccessExtension, valveByteContract, sonoffGridComplete, assessBehavior, brightnessContractComplete, markdown, summarize } from "./parity-report.mjs";
import { measurementContracts } from "./measurement-contract.mjs";
import { createHash } from "node:crypto";

test("reuses a complete measurement comparison only for the same reference and endpoint", () => {
  const types = ["attributeReport", "readResponse"];
  let calls = 0;
  const battery = {
    cluster:"genPowerCfg", type:types,
    convert(_model, {data}) {
      calls++;
      return data.batteryVoltage === 255 ? {} : {voltage:data.batteryVoltage * 100};
    },
  };
  const wire = Buffer.alloc(256 * 9);
  for (let raw = 0; raw < 255; raw++) {
    wire[raw * 9] = 1;
    wire.writeDoubleLE(raw * 100, raw * 9 + 1);
  }
  const sha256 = createHash("sha256").update(wire).digest("hex");
  const source = {endpoint:1, cluster:1, measurement_contract:{min:0, max:255, sha256}};
  const profile = {features:[{key:"voltage", source}]};
  const definition = {fromZigbee:[battery]};
  const compare = measurementContracts({battery});
  assert.equal(compare(profile, definition, definition).voltage.sha256, sha256);
  assert.equal(compare(profile, definition, definition).voltage.sha256, sha256);
  assert.equal(calls, 512);
  assert.deepEqual(compare(profile, definition, {fromZigbee:[{...battery}]}), {});
  assert.deepEqual(compare(profile, definition, {...definition, meta:{multiEndpoint:true}}), {});
  source.endpoint = 2;
  assert.deepEqual(compare(profile, definition, definition), {});
  source.endpoint = 1;
  source.measurement_contract.sha256 = "wrong digest";
  assert.deepEqual(compare(profile, definition, definition), {});
});

test("normalizes documented MQTT aliases without removing access or range differences", () => {
  const reference = normalizeExposes([{type:"light",features:[
    {type:"binary",property:"state",access:7,value_on:"ON",value_off:"OFF",value_toggle:"TOGGLE"},
    {type:"numeric",property:"brightness",access:7,value_min:0,value_max:254,value_step:1},
    {type:"numeric",property:"color_temp",access:7,unit:"mireds"},
  ]}]);
  const local = normalizeExposes([
    {type:"binary",property:"on",access:7,value_on:"ON",value_off:"OFF",value_toggle:"TOGGLE"},
    {type:"numeric",property:"level",access:3,value_min:1,value_max:254},
    {type:"numeric",property:"color_temp",access:7,unit:"mired"},
  ],{},"zhub");
  const diff = compareExposes(reference,local);
  assert.equal(diff.matching.length,2);
  assert.equal(diff.missing.length,0);
  assert.deepEqual(diff.different[0].differences.map(item=>item.field),["access","value_min","value_step"]);
});

test("compares composites, list items, endpoint ids and options without collapsing duplicates", () => {
  const feature = {type:"list",property:"schedule_l1",endpoint:"l1",access:3,length_min:1,length_max:6,
    item_type:{type:"composite",features:[{type:"enum",property:"mode",access:3,values:["auto","manual"]}]}};
  const reference = normalizeExposes([feature],{l1:1});
  const local = normalizeExposes([
    {...feature,length_max:5,item_type:{...feature.item_type,features:[{...feature.item_type.features[0],values:["manual"]}]}},
    {...feature,length_max:5},
  ],{l1:11},"zhub");
  const diff = compareExposes(reference,local);
  assert.equal(diff.total,3);
  assert(diff.different.every(item=>item.differences.some(field=>field.field==="endpoint_id")));
  assert(diff.different.some(item=>item.differences.some(field=>field.field==="length_max")));
  assert(diff.different.some(item=>item.differences.some(field=>field.field==="values")));
  assert(diff.duplicates.zhub.length > 0);
});

test("exact structure and one positive sample cannot grant full support", () => {
  const schema = normalizeExposes([{type:"binary",property:"contact",access:1,value_on:true,value_off:false}]);
  const row = {model:"test",vendor:"Test",source:"generated",exposes:compareExposes(schema,schema),
    setup:{status:"not_applicable",missing:[]},converters:{from:[{index:0,cluster:"ssIasZone",types:["attributeReport","readResponse"]}],to:[]}};
  const sample = {name:"sample",status:"matched",domain:"boolean",observed_properties:["contact"],converter_indices:[0],message_type:"attributeReport",input:1};
  row.behavior = assessBehavior(row,[sample],[]);
  assert.equal(row.behavior.status,"Partially validated");
  assert.equal(row.behavior.untested[0].status,"sampled_match");
  assert.equal(summarize([row]).exact_exposes,1);
  const complete = ["attributeReport","readResponse"].flatMap(message_type=>[0,1].map(input=>({...sample,message_type,input})));
  assert.equal(assessBehavior(row,complete,[]).status,"Fully Supported");
  assert.equal(assessBehavior({...row,dynamic_exposes:true},complete,[]).status,"Partially validated");
  assert.equal(assessBehavior({...row,converters:{...row.converters,on_event:true}},complete,[]).status,"Partially validated");
});


test("Configure preserves bind/report dependencies and allows independent reordering", () => {
  const bind = {kind:"bind",endpoint:1,cluster:6,target_endpoint:1};
  const report = {kind:"report",endpoint:1,cluster:6,attribute:0,data_type:0x10,change:null};
  const separateRead = {kind:"read",endpoint:2,cluster:8,attribute:0,manufacturer:null};
  const expected = {operations:[bind,report,separateRead],unknownReads:[]};
  const zcl = {Utils:{isAnalogDataType:()=>false}};
  assert.equal(compareSetup(expected,[separateRead,bind,report],zcl).status,"sampled_match");
  const wrongOrder = compareSetup(expected,[separateRead,report,bind],zcl);
  assert.equal(wrongOrder.status,"different");
  assert.deepEqual(wrongOrder.order_differences,[{first:bind,then:report}]);
  assert.equal(compareSetup({...expected,unknownReads:[separateRead]},[bind,report,separateRead],zcl).status,"incomplete");
});


test("only collapses identical bindings when no intervening unbind changes the relation", () => {
  const bind = {kind:"bind",endpoint:1,cluster:6,target_endpoint:1};
  const unbind = {...bind,kind:"unbind"};
  const zcl = {Utils:{isAnalogDataType:()=>false}};
  const replay = compareSetup({operations:[bind,bind],unknownReads:[]},[bind],zcl);
  assert.equal(replay.status,"sampled_match");
  assert.deepEqual(replay.redundant_reference_bindings,[bind]);
  assert.equal(compareSetup({operations:[bind,unbind,bind],unknownReads:[]},[bind,unbind],zcl).status,"different");
  assert.equal(compareSetup({operations:[bind,{...bind,target_endpoint:2}],unknownReads:[]},[bind],zcl).status,"different");
});

test("renders Configure results in the Markdown report", () => {
  const report = {
    catalog_version:"test",provenance:{commit:"test",converter:"test",herdsman:"test"},
    case_totals:{inbound:0,outbound:0,matched:0,different:0,unverified:0},
    summary:summarize([]),profiles:[],limitations:[],
  };
  assert.match(markdown(report), /Configure scenarios: 0 sampled matches, 0 differences, 0 incomplete/);
});

test("complete uint8 state coverage requires both messages, one producer and all raw values", () => {
  const schema = normalizeExposes([
    {type:"numeric",property:"brightness_l1",endpoint:"l1",access:1},
    {type:"numeric",property:"brightness_l2",endpoint:"l2",access:1},
  ],{l1:1,l2:2});
  const row = {model:"test",source:"generated",exposes:compareExposes(schema,schema),
    setup:{status:"not_applicable"},converters:{from:[{index:0,types:["attributeReport","readResponse"]}],to:[]}};
  const domain = (key, count) => ["attributeReport","readResponse"].flatMap(message_type =>
    Array.from({length:count},(_,input)=>({name:`${key}/${message_type}/${input}`,status:"matched",input,
      domain:"uint8_complete",feature:key,message_type,
      observed_properties:input === 255 ? [] : [key],
      property_producers:input === 255 ? {} : {[key]:[0]},converter_indices:[0,1]})));
  const l1 = domain("brightness_l1",256);
  const l2 = domain("brightness_l2",255);
  const states = result => Object.fromEntries(result.coverage.map(item=>[item.property,item.directions.state.status]));
  assert.deepEqual(states(assessBehavior(row,[...l1,...l2],[])),{brightness_l1:"verified",brightness_l2:"sampled_match"});
  l1[255].status = "unverified";
  l1[255].observed_properties = [];
  assert.equal(states(assessBehavior(row,l1,[])).brightness_l1,"unverified");
});

test("brightness coverage requires both complete state domains, restored levels and rejection cases", () => {
  const checks = [];
  const add = (brightness_case,status="matched")=>checks.push({domain:"brightness_contract",brightness_case,status});
  for (const initial of ["on","off"]) {
    for (let value=0; value<256; value++) add(`${initial}/${value}`);
    for (const variant of ["declared-min","preserve-zero","preserve","force-on-zero","force-off",
      "force-off-fade","toggle","zero-transition","fractional","max-transition","percent"])
      add(`${initial}/${variant}`);
  }
  for (const name of ["option","restore","fixed-on-level"]) add(name);
  for (const name of ["negative-level","level-overflow","non-numeric","negative-transition","transition-overflow"])
    add(name,"matched_rejection");
  assert.equal(brightnessContractComplete(checks),true);
  assert.equal(brightnessContractComplete(checks.filter(test=>test.brightness_case !== "off/255")),false);
  const restore = checks.find(test=>test.brightness_case === "restore");
  restore.status = "unverified";
  assert.equal(brightnessContractComplete(checks),false);
  restore.status = "matched";
  checks.at(-1).status = "matched";
  assert.equal(brightnessContractComplete(checks),false);
});

test("temperature fallback validates the wire case without converting upstream exceptions into matches", async () => {
  const {temperatureFunctionalEvidence} = await import("./color-contract.mjs");
  const attribute = {max:0xfeff,special:{0:"Undefined"}};
  assert.equal(temperatureFunctionalEvidence({input:0},{},{color_temp:0},attribute),
    "reserved_temperature_not_published");
  assert.equal(temperatureFunctionalEvidence({input:65535},{},{color_temp:65535},attribute),
    "reserved_temperature_not_published");
  const unphysical = {input:1,temperature_domain:"unphysical_mired"};
  const state = {color_temp:1,color_mode:"color_temp"};
  assert.equal(temperatureFunctionalEvidence(unphysical,state,{color_temp:1},attribute),
    "raw_temperature_preserved_without_inventing_color");
  assert.equal(temperatureFunctionalEvidence(unphysical,{...state,color:{x:0,y:0}},{color_temp:1},attribute),undefined);
  assert.equal(temperatureFunctionalEvidence(unphysical,state,undefined,attribute),undefined);
  assert.equal(temperatureFunctionalEvidence({input:65535},{color_temp:65535},{color_temp:65535},attribute),undefined);
});

test("temperature exceptions remain attached to STATE when the reference emitted no property", () => {
  const schema = normalizeExposes([{type:"numeric",property:"color_temp",access:1}]);
  const row = {model:"temperature",source:"generated",exposes:compareExposes(schema,schema),
    setup:{status:"not_applicable"},converters:{from:[],to:[]}};
  const behavior = assessBehavior(row,[{
    feature:"color_temp",temperature_domain:"invalid_zcl",input:0,status:"unverified",
  }],[]);
  assert.equal(behavior.coverage[0].directions.state.status,"unverified");
  assert.equal(behavior.status,"Partially validated");
});

test("temperature coverage needs every mired on both inbound message types and the startup sentinel", async () => {
  const {temperatureComplete}=await import("./color-contract.mjs");
  const key="color_temp_startup", feature={mqtt_property:key,value_min:150,value_max:152};
  const cases=["attributeReport","readResponse"].flatMap(message_type=>[150,151,152,65535].map(input=>({
    domain:"temperature_wire",feature:key,message_type,status:"matched",observed_properties:[key],input,
  })));
  assert.equal(temperatureComplete(feature,"state",cases),true);
  assert.equal(temperatureComplete(feature,"state",cases.slice(0,-1)),false);
  assert.equal(temperatureComplete(feature,"state",cases.filter(t=>t.input!==151)),false);
  cases[0].observed_properties=[];
  assert.equal(temperatureComplete(feature,"state",cases),false);
});

test("temperature writes require distinct ON/OFF frames, transitions, presets and rejections", async () => {
  const {temperatureComplete,addStandardColorWrites}=await import("./color-contract.mjs");
  const feature={path:["color_temp"],mqtt_property:"color_temp",value_min:150,value_max:154};
  const cases=[];
  addStandardColorWrites(cases,{},feature,{model:"fixture"},[150,154],true);
  for (const t of cases) t.status=/\/(invalid|transition\/(-1|6553\.6))$/.test(t.color_case)?"matched_rejection":"matched";
  for (const t of cases.filter(t=>t.color_case.includes("/mired/"))) {
    const v=t.message.color_temp;
    t.endpoint=1;
    t.actual={frames:[{endpoint:1,cluster:768,manufacturer:null,frame_type:1,command:10,payload:[v&255,v>>8,0,0]}]};
  }
  assert.equal(temperatureComplete(feature,"set",cases),true);
  for (const omitted of ["off/mired/152","on/neutral","dynamic-min","off/transition/-1"])
    assert.equal(temperatureComplete(feature,"set",cases.filter(t=>t.color_case!==omitted)),false);
  cases.find(t=>t.color_case==="on/mired/153").actual.frames[0].payload[0]=150;
  assert.equal(temperatureComplete(feature,"set",cases),false);
});

test("an extra lifecycle handler or synthetic OTA selection cannot satisfy the full-support gate", async () => {
  const {philipsLifecycle}=await import("./philips-parity.mjs");
  const registration=()=>{}, other=()=>42;
  const proof=await philipsLifecycle({extend:[{onEvent:[registration,other]}]}, {}, registration);
  assert.equal(proof.verified,false);
  const row={model:"test",source:"generated",setup:{status:"not_applicable"},
    converters:{from:[],to:[],on_event:true,ota:true},lifecycle_validation:proof,ota_validation:{matched:10,total:10}};
  const open=assessBehavior(row,[],[]).prerequisites;
  assert.ok(open.some(s=>s.includes("onEvent")) && open.some(s=>s.includes("OTA")));
});

test("full temperature STATE coverage retains strict reference exceptions and blocks unproven errors", () => {
  const key="color_temp";
  const schema=normalizeExposes([{type:"numeric",property:key,access:1,value_min:150,value_max:152}]);
  const row={source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[],to:[]}};
  const valid=["attributeReport","readResponse"].flatMap(message_type=>[150,151,152].map(input=>({
    domain:"temperature_wire",feature:key,message_type,status:"matched",observed_properties:[key],input,
  })));
  const negative={cluster:0x0300,feature:key,temperature_domain:"invalid_zcl",input:0,status:"unverified",
    diagnosis:{category:"reference_color_sync_error"},functional_validation:"reserved_temperature_not_published"};
  const complete=assessBehavior(row,[...valid,negative],[]);
  assert.equal(complete.status,"Fully Supported");
  assert.equal(complete.coverage[0].directions.state.strict_status,"unverified");
  assert.equal(complete.coverage[0].directions.state.reference_exceptions.length,1);
  assert.equal(complete.cases.unverified,1);
  for (const exception of [
    {...negative,functional_validation:undefined},
    {...negative,input:151,temperature_domain:"reported_mired"},
    {...negative,status:"different"},
  ]) assert.notEqual(assessBehavior(row,[...valid,exception],[]).status,"Fully Supported");
  assert.notEqual(assessBehavior(row,[...valid.slice(1),negative],[]).status,"Fully Supported");
});

test("Philips OTA evidence requires a captured identity and hardware-compatible verified header", async () => {
  const {auditPhilipsOta}=await import("./philips-ota-evidence.mjs");
  const profiles=["lamp","other"].map(model=>({model,vendor:"Philips",converters:{ota:true}}));
  const image={manufacturerCode:0x100b,imageType:0x114,fileVersion:7,hardwareVersionMin:2,sha512:"digest",url:"image"};
  const firmware=new Map([["digest",{header:{minimum_hardware:2,maximum_hardware:4}}]]);
  const device={model:"lamp",ota_file_version:6,state:{update:{update_available:true,installed_version:6,latest_version:7,source:"image"}}};
  const audit=queries=>auditPhilipsOta(profiles,[image],firmware,[device],queries);
  assert.equal(audit([])[0].observed_offers[0].status,"observed_offer_incomplete");
  assert.equal(audit([])[0].status,"device_query_unverified");
  const query={model:"lamp",source:"capture fixture",query_body:"010b101401070000000300"};
  assert.equal(audit([query])[0].status,"observed_identity_header_verified");
  assert.equal(audit([query])[1].status,"device_query_unverified");
  for (const query_body of ["010b101401070000000500","000b10140107000000","010b101501070000000300"])
    assert.equal(audit([{...query,query_body}])[0].status,"device_query_unverified");
});

test("completed OTA simulation satisfies only the OTA prerequisite without a physical installation", () => {
  const schema=normalizeExposes([{type:"numeric",property:"temperature",access:1}]);
  const row={source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[],to:[],ota:true}};
  const before=assessBehavior(row,[],[]);
  assert.ok(before.blockers.includes("OTA behavior lacks completed simulation coverage"));
  row.ota_validation={simulation_verified:true,physical_installation:"not_tested"};
  const after=assessBehavior(row,[],[]);
  assert.deepEqual(after.blockers,["Incomplete converter coverage"]);
  assert.equal(after.physical_hardware,"not_tested");
});

test("StartUpOnOff STATE checks all raw values and suppresses reserved values", () => {
  const key="power_on_behavior";
  const modes={0:"off",1:"on",2:"toggle",255:"previous"};
  const schema=normalizeExposes([{type:"enum",property:key,access:1,values:Object.values(modes)}]);
  const row={source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[{index:0,types:["attributeReport","readResponse"]}],to:[]}};
  const cases=["attributeReport","readResponse"].flatMap(message_type=>Array.from({length:256},(_,input)=>({
    feature:key,domain:"uint8_complete",message_type,input,status:"matched",converter_indices:[0],
    observed_properties:modes[input] ? [key] : [],actual:modes[input] ? {[key]:modes[input]} : {},
  })));
  const status=tests=>assessBehavior(row,tests,[]).coverage[0].directions.state.status;
  assert.equal(status(cases),"verified");
  assert.equal(status(cases.slice(0,-1)),"sampled_match");
  cases[2].actual[key]="on";
  assert.equal(status(cases),"sampled_match");
  cases[2].actual[key]="toggle";
  cases[254].actual[key]="off";
  assert.equal(status(cases),"sampled_match");
});

test("converter gap audit counts directions and features independently of blocker categories", async () => {
  const {converterGaps}=await import("./converter-gaps.mjs");
  const id='[null,"brightness"]';
  const make=(model,directions,extension=false)=>({model,vendor:"Philips",manufacturer:null,behavior:{
    blockers:["Incomplete converter coverage",...(extension ? ["Intentional extension"] : [])],
    intentional_extensions:extension ? [{}] : [],coverage:[{id,property:"brightness",directions}],
    differences:[],unexercised_converters:{from:[],to:[]},
  }});
  const match={status:"sampled_match",passed:2,unverified:0,failed:0};
  const report=converterGaps({profiles:[make("one",{state:match}),make("two",{state:match,set:match}),
    make("gradient",{state:match},true)]});
  assert.equal(report.all.profiles,3);
  assert.equal(report.priority.only_converter_coverage,2);
  assert.equal(report.priority.single_feature.length,2);
  assert.deepEqual(report.priority.single_direction.map(row=>row.model),["one"]);
  assert.equal(report.priority.features[0].profiles,2);
  assert.equal(report.priority.directions.find(row=>row.direction==="set").statuses.sampled_match,1);
});

test("Philips STATE requires both ZCL and Philips2 producer coverage", () => {
  const key="state";
  const schema=normalizeExposes([{type:"binary",property:key,access:1,value_on:"ON",value_off:"OFF"}]);
  const row={vendor:"Philips",source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:["genOnOff","manuSpecificPhilips2"].map((cluster,index)=>({
      cluster,index,types:["attributeReport","readResponse"],
    })),to:[]}};
  const cases=["boolean","philips2_wire"].flatMap((domain,index)=>
    ["attributeReport","readResponse"].flatMap(message_type=>[0,1].map(input=>({
      feature:key,domain,message_type,input,status:"matched",converter_indices:[index],
      observed_properties:[key],property_producers:{state:[index]},
    }))));
  const state=tests=>assessBehavior(row,tests,[]).coverage[0].directions.state.status;
  assert.equal(state(cases),"verified");
  assert.equal(state(cases.slice(0,-1)),"sampled_match");
  cases.at(-1).status="different";
  assert.equal(state(cases),"different");
});

test("Philips temperature STATE requires the declared range from both wire producers", () => {
  const key="color_temp";
  const schema=normalizeExposes([{type:"numeric",property:key,access:1,value_min:150,value_max:151}]);
  const row={source:"generated",vendor:"Philips",exposes:compareExposes(schema,schema),
    setup:{status:"not_applicable"},converters:{from:[{index:0,cluster:"lightingColorCtrl"},
      {index:1,cluster:"manuSpecificPhilips2"}],to:[]}};
  const cases=["attributeReport","readResponse"].flatMap(message_type=>[
    ...[150,151].map(input=>({feature:key,message_type,input,domain:"temperature_wire",
      status:"matched",observed_properties:[key],converter_indices:[0]})),
    ...[0,1,150,151,65535].map(input=>({feature:key,message_type,input,domain:"philips2_temperature_wire",
      status:"matched",observed_properties:[key],actual:{color_temp:input},converter_indices:[1]})),
  ]);
  const state=tests=>assessBehavior(row,tests,[]).coverage[0].directions.state.status;
  assert.equal(state(cases),"verified");
  assert.equal(state(cases.slice(0,-1)),"sampled_match");
});

test("valid Philips color commands leave strict converter differences visible", async () => {
  const {philipsColorValidSetComplete}=await import("./color-contract.mjs");
  const {converterGaps}=await import("./converter-gaps.mjs");
  const feature={path:["color/color_xy"],mqtt_property:"color",access:2,type:"composite"};
  const id=JSON.stringify([null,feature.path[0]]);
  const row={model:"Hue test",vendor:"Philips",source:"generated",exposes:{total:1,matching:[{id,feature}],missing:[],different:[],duplicates:{zhub:[]}},
    setup:{status:"not_applicable"},converters:{from:[],to:[]}};
  const state=[
    ["xy",1.25,[1,2,3,4]],["rgb",0.15,[2,3,4,5]],["rgb-array",2.5,[3,4,5,6]],["xy-min",0,[0,0,0,0]],
    ["xy-x-max",6553.4,[255,255,0,0]],["xy-y-max",0.15,[0,0,255,255]],
  ].map(([color_case,transition,coordinates])=>{
    const time=Math.trunc(transition*10);
    return {domain:"color_contract",color_case,name:color_case,audit_property:id,endpoint:1,
      message:{transition},status:"matched",actual:{frames:[{endpoint:1,frame_type:1,cluster:768,manufacturer:null,
        command:7,payload:[...coordinates,time&255,time>>8,0,0]}]}};
  });
  for (const color_case of ["xy-negative","xy-overflow"]) state.push({
    domain:"color_contract",color_case,name:color_case,audit_property:id,status:"matched_rejection",actual:{rejected:true,frames:[]},
  });
  assert.equal(philipsColorValidSetComplete(feature,state),true);
  assert.equal(philipsColorValidSetComplete(feature,state.slice(1)),false);
  state.push({domain:"color_contract",color_case:"rgb-invalid",name:"rgb-invalid",audit_property:id,status:"different"});
  row.behavior=assessBehavior(row,[],state);
  assert.equal(row.behavior.coverage[0].directions.set.valid_color_commands_verified,true);
  assert.equal(row.behavior.coverage[0].directions.set.status,"different");
  assert.notEqual(row.behavior.status,"Fully Supported");
  assert.equal(converterGaps({profiles:[row]}).priority.only_converter_differences,1);
});

test("Philips HS STATE requires correct evidence for both wires and partial updates", async () => {
  const {philipsColorStateComplete}=await import("./color-contract.mjs");
  const feature={path:["color/color_hs"],mqtt_property:"color",access:1};
  const pairs=[["zero",0,0,0,0],["hue-max",254,0,360,0],["sat-max",0,254,0,100],
    ["midpoint",127,127,180,50],["edge",253,1,359,0],["mixed",89,196,126,77]];
  const cases=["attributeReport","readResponse"].flatMap(message_type=>[
    ...pairs.map(([name,...values])=>[`zcl/${name}`,...values]),
    [`hs-split-${message_type}/seed`,64,127,91,50],
    [`hs-split-${message_type}/hue`,91,127,129,50],
    [`hs-split-${message_type}/sat`,91,203,129,80],
  ].map(([color_case,h,s,hue,saturation])=>({
    domain:"philips_color_state",message_type,color_case,color_raw:[h,s],cluster:0x0300,
    status:"matched",property_producers:{color:[0]},actual:{color_mode:"hs",color:{hue,saturation}},
  })));
  const converters={from:[{cluster:"lightingColorCtrl"}]};
  assert.equal(philipsColorStateComplete(feature,cases,converters),true);
  assert.equal(philipsColorStateComplete(feature,cases.slice(0,-1),converters),false);
  cases.at(-1).actual.color.hue=91;
  assert.equal(philipsColorStateComplete(feature,cases,converters),false);
});


test("enumerates exact bounded Tuya decimal grids, including a declared off-grid maximum", () => {
  const grid = (value_min,value_max,value_step) =>
    tuyaSteppedWrites({type:"numeric",value_min,value_max,value_step});
  assert.deepEqual(grid(-0.3,0.2,0.1),[-0.3,-0.2,-0.1,0,0.1,0.2]);
  assert.deepEqual(grid(30,120,30),[30,60,90,120]);
  assert.deepEqual(grid(10,32,10),[10,20,30,32]);
  assert.equal(grid(1000,10000,100).length,91);
  assert.equal(grid(0,2048,1).length,2049);
  assert.deepEqual(grid(0,800,0.01),[]);
  assert.deepEqual(grid(0,1,0),[]);
  assert.deepEqual(grid(0,1,1/3),[]);
  assert.deepEqual(grid(0,Infinity,1),[]);
});

test("expanded Tuya SET needs every declared value on the same endpoint and datapoint", () => {
  const property="limit", id='[null,"limit"]', endpoint=2, dp=12, max=2049;
  const expose={type:"numeric",property,access:2,value_min:0,value_max:max,value_step:1};
  const schema=normalizeExposes([expose]);
  const row={model:"TS0601",source:"generated",exposes:compareExposes(schema,schema),
    setup:{status:"not_applicable"},converters:{from:[],to:[]},
    coverage_expansion:[{property:id,endpoint,dp,generated:max+1}]};
  const cases=Array.from({length:max+1},(_,value)=>({
    name:`limit/${value}`,status:"matched",endpoint,audit_property:id,domain:"tuya_stepped_write",tuya_dp:dp,
    message:{[property]:value},actual:{frames:[{endpoint,frame_type:1,cluster:0xef00,manufacturer:null,
      command:0,payload:[dp,2,0,4,0,0,value>>8,value&255]}]},
  }));
  const result=cases=>assessBehavior(row,[],cases).coverage[0].directions.set;
  assert.equal(result(cases).status,"verified");
  assert.equal(result(cases.slice(1)).status,"sampled_match");
  cases[0].endpoint=3;
  cases[0].actual.frames[0].endpoint=3;
  assert.equal(result(cases).status,"sampled_match");
  cases[0].status="different";
  assert.equal(result(cases).status,"different");
});

test("generates a new Tuya fingerprint's large SET grid from its profile", async () => {
  const {buildCases}=await import("./parity-cases.mjs");
  const expose={type:"numeric",property:"threshold",access:3,value_min:0,value_max:3000,value_step:1};
  const schema=normalizeExposes([expose]);
  const mapped={vendor:"Tuya",fromZigbee:[{cluster:"manuSpecificTuya",type:["commandDataReport"]}],toZigbee:[]};
  const Zcl={Utils:{getCluster:()=>({ID:0xef00})}};
  const run=(manufacturer,dp)=>buildCases({
    model:"TS0601",manufacturer,exposes:[expose],
    endpoints:[{id:2,in_clusters:[0xef00]}],
    features:[{key:"threshold",access:"read_write",source:{kind:"tuya",endpoint:2,dp,dp_type:2}}],
  },mapped,schema,"Router",Zcl,{});
  for (const [manufacturer,dp] of [["_TZE200_existing",12],["_TZE200_new",17]]) {
    const cases=run(manufacturer,dp);
    const writes=cases.outbound.filter(item=>item.domain==="tuya_stepped_write");
    assert.equal(writes.length,3001);
    assert(writes.every((value,index)=>value.manufacturer===manufacturer && value.endpoint===2 &&
      value.tuya_dp===dp && value.message.threshold===index));
    assert.equal(cases.expandedTuya[0].generated,3001);
    assert(cases.inbound.some(item=>item.domain==="tuya_dp_wire" && item.data[5]===dp));
  }
});

test("compares new and existing Tuya fingerprints across different catalog versions", async () => {
  const {compareExpandedCoverage}=await import("./parity-report.mjs");
  const profile=(manufacturer,status,vendor="Tuya")=>({model:"TS0601",manufacturer,vendor,
    behavior:{status,blockers:status==="Fully Supported"?[]:["Incomplete converter coverage"]}});
  const baseline={catalog_version:"old",profiles:[
    profile("same","Fully Supported"),profile("regressed","Fully Supported"),profile("removed","Fully Supported"),
  ]};
  const current={catalog_version:"new",profiles:[
    profile("same","Fully Supported"),profile("regressed","Partially validated"),
    profile("new-pass","Fully Supported"),profile("new-open","Partially validated"),
    profile("other-vendor","Fully Supported","IKEA"),
  ]};
  const comparison=compareExpandedCoverage(baseline,current,"Tuya");
  assert.deepEqual(comparison.added_profiles.map(row=>[row.manufacturer,row.status]),[
    ["new-pass","Fully Supported"],["new-open","Partially validated"],
  ]);
  assert.deepEqual(comparison.removed_profiles.map(row=>row.manufacturer),["removed"]);
  assert.deepEqual(comparison.gained.map(row=>row.manufacturer),["new-pass"]);
  assert.deepEqual(comparison.lost.map(row=>row.manufacturer),["regressed","removed"]);
});

test("reports new catalog fingerprints with actual validation and blockers", async () => {
  const {describeNewTuyaProfiles}=await import("./parity-report.mjs");
  const row=(manufacturer,vendor,status,blockers)=>({model:"TS0601",manufacturer,vendor,behavior:{status,blockers}});
  const profiles=[
    row("old","Tuya","Fully Supported",[]),
    row("supported","Tuya","Fully Supported",[]),
    row("open","Tuya","Partially validated",["OTA behavior lacks completed simulation coverage"]),
    row("other","IKEA","Fully Supported",[]),
    {...row("oem","OEM","Fully Supported",[]),tuya_datapoints:true},
  ];
  const additions=profiles.slice(1).map(({model,manufacturer})=>({model,manufacturer}));
  const results=describeNewTuyaProfiles(profiles,additions);
  assert.deepEqual(results.map(row=>[row.manufacturer,row.status,row.blockers]),[
    ["supported","Fully Supported",[]],
    ["open","Partially validated",["OTA behavior lacks completed simulation coverage"]],
    ["oem","Fully Supported",[]],
  ]);
});

test("ZCL battery proof needs exact half percentages and preserves strict reserved-value differences", () => {
  const schema=normalizeExposes([{type:"numeric",property:"battery",access:1}]);
  const row={model:"new",source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[{index:0,cluster:"genPowerCfg",types:["attributeReport","readResponse"]}],to:[]}};
  const cases=["attributeReport","readResponse"].flatMap(message_type=>Array.from({length:256},(_,input)=>{
    const read=message_type==="readResponse";
    const reserved=input>200 && input<255;
    return {name:`${message_type}/${input}`,domain:"zcl_battery_percent",feature:"battery",
      audit_property:'[null,"battery"]',cluster:1,input,message_type,status:reserved?"different":"matched",
      data:[0x18,0,read?1:10,0x21,0,...(read?[0]:[]),0x20,input],
      actual:input<=200?{battery:input/2}:{},expected:input<255?{battery:input/2}:{},
      property_producers:{battery:[0]}};
  }));
  const proof=assessBehavior(row,cases,[]).coverage[0].directions.state;
  assert.equal(proof.status,"verified");
  assert.equal(proof.strict_status,"different");
  assert.equal(proof.reserved_battery_values_rejected,108);
  cases[1].actual.battery=0;
  assert.equal(assessBehavior(row,cases,[]).coverage[0].directions.state.status,"different");
});


test("Tuya binary enum and numeric datapoints exercise wire values and boundaries", async () => {
  const {tuyaWireValues}=await import("./parity-cases.mjs");
  const enumerated=tuyaWireValues(4,"binary");
  assert.deepEqual(enumerated,Array.from({length:256},(_,value)=>value));
  const numeric=tuyaWireValues(2,"binary");
  for (const value of [0,1,2,255,256,-1,-2147483648,2147483647]) assert(numeric.includes(value));
});

test("Tuya STATE proof treats a full enum byte and sampled 32-bit values differently", async () => {
  const {tuyaReportTypes,tuyaWireValues}=await import("./parity-cases.mjs");
  const schema=normalizeExposes([{type:"binary",property:"presence",access:1,value_on:true,value_off:false}]);
  const row={model:"test",source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[{index:0,cluster:"manuSpecificTuya",types:[...tuyaReportTypes.keys()]}],to:[]}};
  function cases(type) {
    return [...tuyaReportTypes].flatMap(([message_type,command])=>tuyaWireValues(type,"binary").map(input=>({
      name:`${message_type}/${input}`,domain:"tuya_dp_wire",cluster:0xef00,
      data:[0x19,0,command,0,1,3,type],input,message_type,status:"matched",
      audit_property:'[null,"presence"]',actual:{presence:input===1},property_producers:{presence:[0]},
    })));
  }
  const state=fixtures=>assessBehavior(row,fixtures,[]).coverage[0].directions.state.status;
  assert.equal(state(cases(4)),"verified");
  assert.equal(state(cases(4).slice(1)),"sampled_match");
  assert.equal(state(cases(2)),"sampled_match");
});

test("strict binary lookup proves every enum code against the reference result or rejection", async () => {
  const {tuyaReportTypes}=await import("./parity-cases.mjs");
  const schema=normalizeExposes([{type:"binary",property:"quiet",access:1,value_on:"ON",value_off:"OFF"}]);
  const row={model:"test",source:"generated",exposes:compareExposes(schema,schema),setup:{status:"not_applicable"},
    converters:{from:[{index:0,cluster:"manuSpecificTuya",types:[...tuyaReportTypes.keys()]}],to:[]}};
  const cases=[...tuyaReportTypes].flatMap(([message_type,command])=>Array.from({length:256},(_,input)=>{
    const matched=input===1 || input===2;
    return {name:`${message_type}/${input}`,domain:"tuya_dp_wire",cluster:0xef00,
      data:[0x19,0,command,0,1,3,4],input,message_type,audit_property:'[null,"quiet"]',tuya_strict_binary:[2,1],
      status:matched ? "matched" : "unverified",actual:matched ? {quiet:input===2 ? "ON" : "OFF"} : {},
      ...(matched ? {property_producers:{quiet:[0]}} : {diagnosis:{category:"reference_rejects_raw_enum"},
        reason:`Value '${input}' is not allowed, expected one of 1,2`})};
  }));
  const state=()=>assessBehavior(row,cases,[]).coverage[0].directions.state;
  assert.equal(state().status,"verified");
  assert.equal(state().tuya_reference_rejections,1270);
  cases[0].reason="Value '0' is not allowed, expected one of 1,3";
  assert.equal(state().status,"unverified");
});

test("Tuya numeric boolean contract requires the same active value and unique datapoint mapping", async () => {
  const {tuyaNumericBinaryContracts}=await import("./parity-setup.mjs");
  const datapoints={cluster:"manuSpecificTuya"};
  const trueFalse=valueTrue=>({from:(v) => v === valueTrue.valueOf()});
  const trueFalse0=trueFalse(0);
  const trueFalse1=trueFalse(1);
  const tuya={fz:{datapoints},valueConverter:{trueFalse0,trueFalse1}};
  const native={features:[{key:"presence",source:{kind:"tuya",dp_type:2,dp:3,endpoint:1,binary_on:1}}]};
  const compare=entries=>tuyaNumericBinaryContracts({fromZigbee:[datapoints],meta:{tuyaDatapoints:entries}},native,tuya);
  assert.deepEqual(compare([[3,"presence",trueFalse1]]),[{key:"presence",dp:3,endpoint:1,on:1,converter:0}]);
  assert.deepEqual(compare([[3,"presence",trueFalse0]]),[]);
  assert.deepEqual(compare([[3,"presence",trueFalse1],[3,"secondary",trueFalse1]]),[]);
  assert.deepEqual(compare([[3,"presence",trueFalse1],[4,"presence",trueFalse1]]),[]);
  trueFalse1.from=value=>value>=1;
  assert.deepEqual(compare([[3,"presence",trueFalse1]]),[]);
});

test("bounds a Tuya raw integer wire grid without an advertised step", () => {
  const expose = {type:"numeric",value_min:10,value_max:180};
  assert.deepEqual(tuyaRawIntegerWrites(expose,171), Array.from({length:171},(_,index)=>index+10));
  assert.deepEqual(tuyaRawIntegerWrites(expose,170), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose,value_step:1},171), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose,value_min:10.1},171), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose,value_min:-1},200), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose,value_max:0x80000000},171), []);
});

test("covers the exact scaled Tuya wire grid without an advertised step", () => {
  const expose = {type:"numeric", value_min:0, value_max:60};
  assert.deepEqual(tuyaRawIntegerWrites(expose, 601, 10),
    Array.from({length:601}, (_, index) => index / 10));
  assert.deepEqual(tuyaRawIntegerWrites(expose, 600, 10), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose, value_min:0.05}, 601, 10), []);
  assert.deepEqual(tuyaRawIntegerWrites({...expose, value_min:null}, 601, 10), []);
});

test("SONOFF verification requires every step and distinct matching wire values", () => {
  const feature={mqtt_property:"example",type:"numeric",value_min:0,value_max:2,value_step:1};
  function sample(value,wire=value) {
    const frames=[{cluster:0xfc11,frame_type:0,endpoint:1,command:2,manufacturer:null,payload:[1,0,32,wire]}];
    return {domain:"sonoff_grid",status:"matched",message:{example:value},expected:{frames},actual:{frames}};
  }
  const grid=[sample(0),sample(1),sample(2)];
  assert.ok(sonoffGridComplete(feature,grid));
  assert.ok(!sonoffGridComplete(feature,grid.slice(1)));
  assert.ok(!sonoffGridComplete(feature,[sample(0),sample(0),sample(2)]));
  assert.ok(!sonoffGridComplete(feature,[sample(0),sample(1,0),sample(2)]));
  grid[1].actual=sample(2).actual;
  assert.ok(!sonoffGridComplete(feature,grid));
});

test("TRVZB byte validation needs every read and report, including reserved values", () => {
  const key="screen_orientation";
  const rows=Array.from({length:512},(_,i)=>{
    const read=i>=256, input=i%256;
    const value=({0:"flipped",2:"standard"})[input];
    return {input,feature:key,domain:"uint8_complete",endpoint:1,cluster:64529,
      message_type:read?"readResponse":"attributeReport",
      data:[24,7,read?1:10,33,0,...(read?[0]:[]),32,input],
      ...(value ? {actual:{[key]:value},expected:{[key]:value},property_producers:{[key]:[7]},status:"matched"} :
        {status:"unverified",expected:null,actual:{},diagnosis:{category:"reference_rejects_raw_enum"}})};
  });
  assert.equal(valveByteContract(key,rows).length,508);
  assert.equal(valveByteContract(key,rows.slice(1)),undefined);
  rows[257].actual={[key]:"standard"};
  assert.equal(valveByteContract(key,rows),undefined);
});

test("Hue optional reporting cannot cover a missing upstream operation or a bad wire", () => {
  const Zcl={Utils:{isAnalogDataType:type=>type===32}};
  const operations=[6,8].flatMap(cluster=>[
    {kind:"bind",cluster,endpoint:11,target_endpoint:1},
    {kind:"report",cluster,endpoint:11,attribute:0,manufacturer:null,data_type:cluster===6?16:32,
      min:cluster===6?0:1,max:300,change:cluster===6?null:1},
  ]);
  const native={endpoints:[{id:11,in_clusters:[6,8,0xfc03]}],reporting_wire:[6,8].map(cluster=>({
    endpoint:11,cluster,bind:[8,7,6,5,4,3,2,1,11,cluster,0,3,24,23,22,21,20,19,18,17,1],
    configure:[0,7,6,0,0,0,...(cluster===6?[16,0,0,44,1]:[32,1,0,44,1,1])],
  }))};
  const setup=compareSetup({operations:[],unknownReads:[]},operations,Zcl);
  setup.scenarios={absent:"different",populated:"different"};
  setup.reporting_comparison={scope:"optional_availability_reporting",operations,wires:native.reporting_wire};
  const row={vendor:"Philips",setup,exposes:{matching:[]}};
  assert.ok(hueAvailabilityVerified(row));
  setup.missing.push(operations[0]);
  assert.ok(!hueAvailabilityVerified(row));
  setup.missing.pop();
  setup.reporting_comparison.wires[1].configure[9]=45;
  assert.ok(!hueAvailabilityVerified(row));
});

test("battery extension requires both complete STATE and an exact read-only wire contract",()=>{
  const id='[null,"battery"]';
  const expected={access:1,mqtt_property:"battery",type:"numeric",unit:"%",value_min:0,value_max:100};
  const actual={...expected,access:5};
  const row={exposes:{total:1,matching:[],missing:[],different:[{id,expected,actual}]},
    battery_get_validation:{verified:true,wire:[0,7,0,33,0],cluster:1,endpoint:1}};
  const coverage=[{id,directions:{state:{status:"verified",zcl_battery_verified:true}}}];
  assert.ok(batteryAccessExtension(row,coverage));
  assert.ok(!batteryAccessExtension(row,[]));
  actual.access=7;
  assert.ok(!batteryAccessExtension(row,coverage));
  actual.access=5;
  actual.value_max=200;
  assert.ok(!batteryAccessExtension(row,coverage));
  actual.value_max=100;
  row.battery_get_validation.wire[3]=32;
  assert.ok(!batteryAccessExtension(row,coverage));
});

test("thermostat aliases require the same values, both paths and a full converter digest",()=>{
  const key="local_temperature_calibration";
  const row={vendor:"SONOFF",model:"TRVZB",reference:{model:"TRVZB"},measurement_contracts:{
    [key]:{min:-128,max:127,cluster:513,endpoint:1,producer:0,sha256:"ab".repeat(32),
      message_types:["attributeReport","readResponse"]}}};
  const cases=[false,true].flatMap(read=>[-128,-125,0,127].map(input=>({
    input,feature:key,cluster:513,endpoint:1,message_type:read?"readResponse":"attributeReport",
    data:[24,1,read?1:10,16,0,...(read?[0]:[]),40,input&255],
    expected:{[key]:input/10},actual:{[key]:input/10,temperature_calibration:input/10},
    property_producers:{[key]:[0]},status:"different",
  })));
  assert.equal(valveStateContract(row,key,cases).wire_values,256);
  assert.ok(!valveStateContract(row,key,cases.slice(1)));
  assert.ok(!valveStateContract({...row,measurement_contracts:{}},key,cases));
  cases[0].actual.temperature_calibration=1;
  assert.ok(!valveStateContract(row,key,cases));
  cases[0].actual.temperature_calibration=-12.8;
  cases[0].actual[key]=1;
  assert.ok(!valveStateContract(row,key,cases));
});

test("legacy brightness state proves every valid and reserved byte in both report paths", () => {
  const values=["low","middle","high","strong"];
  const feature={type:"enum",mqtt_property:"brightness_state",values};
  const types=["commandDataResponse","commandDataReport"];
  const converters={from:[{cluster:"manuSpecificTuya",types}]};
  const cases=[];
  for (const [message_type,cmd] of tuyaReportTypes) {
    for (let input=0;input<256;input++) {
      const active=types.includes(message_type);
      const known=active && input<4;
      const expected=known ? {brightness_state:values[input]} : {};
      cases.push({domain:active?"tuya_dp_wire":"legacy_tuya_ignored_report",message_type,input,
        cluster:0xef00,data:[25,1,cmd,0,1,1,4,0,1,input],status:"matched",expected,actual:{...expected},
        property_producers:known?{brightness_state:[0]}:{},converter_indices:active?[0]:[]});
    }
  }
  const proof=()=>tuyaStateProof(feature,cases,converters,null,true);
  assert.deepEqual(proof(),[]);
  cases[255].actual={brightness_state:"low"};
  assert.equal(proof(),undefined);
  cases[255].actual={};
  cases[260].converter_indices=[];
  assert.equal(proof(),undefined);
  cases[260].converter_indices=[0];
  cases.splice(2,1);
  assert.equal(proof(),undefined);
});

test("legacy toggle proof requires inversion on the correct DP and rejection without state", () => {
  const frame = value => [{endpoint:1,cluster:0xef00,manufacturer:null,frame_type:1,command:0,payload:[2,1,0,1,value]}];
  const feature = {mqtt_property:"state_l2",value_toggle:"TOGGLE"};
  const proof = {channel:"l2",dp:2,endpoint:1,on_off_verified:true};
  const cases = [{message:{state_l2:"ON"}},{message:{state_l2:"OFF"}},
    ...["unknown","on","off"].map((name,i)=>({
      tuya_toggle_case:name,tuya_relay_state:[undefined,true,false][i],tuya_dp:2,endpoint:1,channel:"l2",
      message:{state_l2:"TOGGLE"},status:i===1?"matched":"different",expected:{frames:frame(0)},
      actual:i ? {frames:frame(i-1)} : {rejected:true,reason:"state is unknown",frames:[]}
    }))];
  assert.equal(legacyToggleProof(feature,cases,proof),true);
  assert.equal(legacyToggleProof(feature,cases.slice(1),proof),false);
  assert.equal(legacyToggleProof(feature,cases,{...proof,dp:1}),false);
  for (const i of [2,4]) {
    const altered = structuredClone(cases);
    altered[i].actual = {frames:frame(0)};
    assert.equal(legacyToggleProof(feature,altered,proof),false);
  }
});

test("Tuya scene initialization requires Basic reads on both sides of binding", () => {
  const basic=[4,0,1,5,7,65534].map(attribute=>({kind:"read",cluster:0,endpoint:1,attribute,manufacturer:null}));
  const bind={kind:"bind",cluster:6,endpoint:1,target_endpoint:1};
  const expected={operations:[...basic,bind,...basic],unknownReads:[]};
  assert.equal(compareSetup(expected,expected.operations,{}).status,"sampled_match");
  assert.equal(compareSetup(expected,[...basic,bind],{}).status,"different");
  assert.equal(compareSetup(expected,[...basic,...basic,bind],{}).status,"different");
});

test("scene enum proof fails closed on dropped bytes, unexpected errors or unsafe output", () => {
  const f={path:["switch_mode"],mqtt_property:"switch_mode_l2",endpoint:"l2",endpoint_id:2,
    type:"enum",values:["scene","switch"]};
  const cases=Array.from({length:512},(_,i)=>{
    const raw=i%256, read=i>=256;
    const actual=raw<2 ? {switch_mode_l2:raw?"scene":"switch"} : {};
    return {feature:f.mqtt_property,domain:"tuya_scene_enum",cluster:0xe001,endpoint:2,
      data:[24,0,read?1:10,32,208,...(read?[0]:[]),48,raw],input:raw,
      message_type:read?"readResponse":"attributeReport",actual,expected:raw<2?actual:null,
      status:raw<2?"matched":"unverified",reason:"Expected one of: 0, 1, got: '"+raw+"'"};
  });
  assert.equal(sceneStateProof(f,cases).exceptions.length,508);
  assert.equal(sceneStateProof(f,cases.slice(1)),undefined);
  for (const patch of [{endpoint:1},{reason:"timeout"},{actual:{switch_mode_l2:"scene"}},{input:4}]) {
    assert.equal(sceneStateProof(f,cases.with(3,{...cases[3],...patch})),undefined);
  }
});

test("timer write proof needs full domain evidence, correct wire target and safe rejection", () => {
  const feature={type:"numeric",path:["countdown"],mqtt_property:"countdown_l2",endpoint:"l2",endpoint_id:2,
    value_min:0,value_max:43200,value_step:1,unit:"s"};
  const proof={verified:true,endpoint:2,identity:65536,encoded:43201,rejected:22335};
  const writes=[0,1,60,255,256,43199,43200].map(value=>{
    const frames=[{endpoint:2,cluster:6,manufacturer:null,command:66,frame_type:1,
      payload:[0,value&255,value>>8,value&255,value>>8]}];
    return {status:"matched",endpoint:2,message:{countdown_l2:value},expected:{frames},actual:{frames}};
  });
  for (const value of [-1,0.5,43201,65535]) writes.push({status:"matched_rejection",endpoint:2,
    message:{countdown_l2:value},expected:{rejected:true},actual:{rejected:true,frames:[]}});
  assert(timerWireProof(feature,"set",writes,proof));
  assert(!timerWireProof(feature,"set",writes,{...proof,encoded:43200}));
  assert(!timerWireProof(feature,"set",writes.slice(0,-1),proof));
  writes[0].actual.frames[0].endpoint=1;
  assert(!timerWireProof(feature,"set",writes,proof));
});

test("Tuya global memory commands require independent channel reports for all enum8 values",()=>{
  for (const key of ["power_on_behavior","power_outage_memory"]) {
    const values=["off","on",key==="power_on_behavior"?"previous":"restore"];
    const f={path:[key],mqtt_property:key,type:"enum",values};
    const cases=[1,2,3].flatMap(endpoint=>Array.from({length:512},(_,i)=>{
      const input=i%256,read=i>=256;
      const actual=input<3 ? {[key+"_l"+endpoint]:values[input]} : {};
      return {feature:key,domain:"tuya_scene_enum",cluster:6,endpoint,input,status:"matched",
        data:[24,0,read?1:10,2,128,...(read?[0]:[]),48,input],actual,expected:actual,
        message_type:read?"readResponse":"attributeReport"};
    }));
    assert.equal(sceneStateProof(f,cases,3).count,1536);
    assert.equal(sceneStateProof(f,cases.slice(0,512),3),undefined);
    for(const patch of [{endpoint:1},{actual:{[key+"_l1"]:"on"}},{actual:{[key]:"on"}},{status:"unverified"}])
      assert.equal(sceneStateProof(f,cases.with(513,{...cases[513],...patch}),3),undefined);
  }
});

test("inactive inching needs both full codec coverage and matching ignored device frames",()=>{
  const row={manufacturer:"test",tuya_switch_channels:1,exposes:{matching:[],additional:[]},
    converters:{from:[{index:8,cluster:"manuSpecificTuya4",types:["attributeReport","readResponse"]}]},
    lifecycle_validation:{verified:true,scope:"tuya_switch_registry",clusters:[["genOnOff",6]]},
    dynamic_exposes_validation:{manufacturer_branches:["test"],inputs:["manufacturerName","modelID","isDummyDevice"]}};
  const frames=[];
  for (const read of [true,false]) for (const flag of [0,1]) for (const secs of [0,1,127,128,255,256,32768,65535]) {
    const input=Buffer.from([flag,secs>>8,secs&255]).toString("base64");
    const test={endpoint:1,cluster:0xe000,input,status:"matched",message_type:read?"readResponse":"attributeReport",
      data:[24,1,read?1:10,3,208,...(read?[0]:[]),66,4,...Buffer.from(input)]};
    const actual={inching_control_set:{inching_control_1:flag?"ENABLE":"DISABLE",inching_time_1:secs}};
    frames.push({...test,domain:"tuya_inching_codec",converter_indices:[8],isolated_inching_codec:1,expected:actual,actual},
      {...test,domain:"tuya_unregistered_inching",converter_indices:[],expectNoConverter:true,expected:{},actual:{}});
  }
  assert.equal(inactiveInchingProof(row,frames).ignored_frames,32);
  for (const [i,patch] of [[0,{actual:{}}],[1,{actual:{unexpected:true}}],[1,{converter_indices:[8]}],
      [1,{status:"unverified"}],[0,{converter_indices:[7]}],[1,{endpoint:2}]])
    assert.equal(inactiveInchingProof(row,frames.with(i,{...frames[i],...patch})),undefined);
  assert.equal(inactiveInchingProof(row,frames.slice(2)),undefined);
  row.lifecycle_validation.clusters.push(["manuSpecificTuya4",0xe000]);
  assert.equal(inactiveInchingProof(row,frames),undefined);
});

test("a masked indicator handler requires verified GET and both SET routes on the backlight attribute",()=>{
  const key="backlight_mode";
  const row={manufacturer:"test",tuya_switch_channels:1,lifecycle_validation:{verified:true},
    dynamic_exposes_validation:{manufacturer_branches:["test"]},
    exposes:{matching:[{feature:{path:[key]}}],additional:[],different:[],missing:[]},
    converters:{to:[{index:1,keys:[key],get:true,set:true},{index:2,keys:[key,"indicator_mode"],get:true,set:true}]},
    backlight_routes:[
      {index:1,rejected:false,calls:[["read","genOnOff",["tuyaBacklightSwitch"]],["write","genOnOff",{tuyaBacklightSwitch:0}],["write","genOnOff",{tuyaBacklightSwitch:1}]]},
      {index:2,rejected:true,calls:[["read","genOnOff",["tuyaBacklightMode"]],["write","genOnOff",{tuyaBacklightMode:0}]]}
    ]};
  const coverage=[{property:key,directions:{state:{status:"verified",scene_wire_cases:512},get:{status:"verified"},set:{status:"verified"}}}];
  const cases=[null,"OFF","ON"].map(value=>{
    const actual={frames:[{endpoint:1,frame_type:0,cluster:6,command:value?2:0,manufacturer:null,
      payload:value?[0,80,48,Number(value==="ON")]:[0,80]}]};
    return {status:"matched",actual,expected:actual,converter_indices:[1],...(value?{message:{[key]:value}}:{read_key:key})};
  });
  assert.equal(shadowedBacklight(row,coverage,cases).shadowed,2);
  assert.equal(shadowedBacklight(row,coverage,cases.slice(1)),undefined);
  for (const patch of [{converter_indices:[2]},{reference_writer:1},{status:"different"},{actual:{frames:[]}}])
    assert.equal(shadowedBacklight(row,coverage,cases.with(2,{...cases[2],...patch})),undefined);
  row.exposes.matching.push({feature:{path:["indicator_mode"]}});
  assert.equal(shadowedBacklight(row,coverage,cases),undefined);
});

test("legacy PM2.5 needs both full ranges and a proven rejection of each negative DP2 frame",()=>{
  const feature={mqtt_property:"pm25",type:"numeric",access:1,unit:"µg/m³",value_min:0,value_max:999,value_step:1};
  const converters={from:[{cluster:"manuSpecificTuya",types:["commandDataResponse","commandDataReport"]}]};
  const cases=[];
  for (const [message_type,cmd] of tuyaReportTypes) {
    const active=converters.from[0].types.includes(message_type);
    for (const input of [-2147483648,-65536,-257,-1,...Array.from({length:1002},(_,i)=>i),8191,8192,8193,65534,65535,2147483647]) {
      const bytes=Buffer.alloc(4);
      bytes.writeInt32BE(input);
      const invalid=active && input<0;
      const expected=active && input<=1000 ? {pm25:input} : {};
      cases.push({message_type,input,cluster:0xef00,feature:"pm25",endpoint:1,
        data:[25,1,cmd,0,1,2,2,0,4,...bytes],domain:active?"tuya_dp_wire":"legacy_tuya_ignored_report",
        status:invalid?"different":"matched",expected,actual:invalid?{}:{...expected},
        diagnosis:invalid?{category:"reference_publishes_negative_pm25"}:undefined,
        property_producers:active && input<=1000?{pm25:[0]}:{},converter_indices:active?[0]:[]});
    }
  }
  const proof=rows=>tuyaStateProof(feature,rows,converters,null,true);
  assert.equal(proof(cases).length,8);
  assert.equal(proof(cases.filter(t=>t.input!==502)),undefined);
  for (const patch of [{actual:{pm25:0}},{diagnosis:null},{endpoint:2},{data:cases[2].data},{expected:{pm25:-1}}])
    assert.equal(proof(cases.with(0,{...cases[0],...patch})),undefined);
  for (const input of [0,999,1000,1001]) {
    const i=cases.findIndex(t=>t.input===input);
    assert.equal(proof(cases.with(i,{...cases[i],actual:{pm25:42}})),undefined);
  }
});
