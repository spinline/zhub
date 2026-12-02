import { compareSetup } from "./parity-setup.mjs";
import assert from "node:assert/strict";
import { test } from "node:test";
import { normalizeExposes, compareExposes } from "./parity-schema.mjs";
import { assessBehavior, brightnessContractComplete, markdown, summarize } from "./parity-report.mjs";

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
