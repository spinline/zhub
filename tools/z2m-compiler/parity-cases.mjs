import assert from "node:assert/strict";
import {addStandardColorWrites} from "./color-contract.mjs";

// Representative inputs cover common wire values and range boundaries.
// Selected finite fields also get exhaustive raw-input cases in buildCases.
const integerTypes = new Map([
  [0x10,[1,false]], [0x18,[1,false]], [0x19,[2,false]], [0x1b,[4,false]],
  [0x20,[1,false]], [0x21,[2,false]], [0x22,[3,false]], [0x23,[4,false]], [0x25,[6,false]],
  [0x28,[1,true]], [0x29,[2,true]], [0x2a,[3,true]], [0x2b,[4,true]],
  [0x30,[1,false]], [0x31,[2,false]],
]);
const properties = {on:"state",level:"brightness",setpoint:"current_heating_setpoint"};
export const tuyaReportTypes = new Map([
  ["commandDataResponse",0x01],["commandDataReport",0x02],["commandDataReportAlt",0x0a],
  ["commandActiveStatusReport",0x06],["commandActiveStatusReportAlt",0x05],
]);
export function tuyaWireValues(type,kind,legacySensor=false,signed8=false) {
  if (signed8) return [...Array.from({length:384},(_,i)=>i-128),-2147483648,-65536,-257,-129,256,65535,2147483647];
  if (type===1 && kind==="binary") return [0,1];
  if ([2,4].includes(type) && ["enum","binary"].includes(kind)) {
    return [...Array.from({length:256},(_,value)=>value),...(type===2 ? [-2147483648,-1,256,2147483647] : [])];
  }
  if (type===2 && kind==="numeric") return [-2147483648,-65536,-257,-1,0,1,97,255,256,
    ...(legacySensor ? [999,1000,1001,8191,8192,8193,65534] : []),65535,2147483647];
  return [];
}

function attributeSamples(source) {
  const type = source.data_type;
  if (type === 0x39) return [0,0.00042,0.0012345].map(value => {
    const wire = Buffer.alloc(4);
    wire.writeFloatLE(value);
    return {value,wire};
  });
  const format = integerTypes.get(type);
  if (!format) return [];
  const [size,signed] = format;
  const edge = 2 ** (size*8-Number(signed))-1;
  const values = type === 0x10 ? [0,1] : signed ? [-edge-1,-125,0,Math.min(2153,edge),edge] :
    [0,1,Math.min(97,edge),edge];
  if (source.cluster===0xfc11 && source.attribute===0x21 && type===0x20) values.push(2);
  if (source.cluster===0x0405 && source.attribute===0 && type===0x21) {
    values.push(9999,10000,10001);
  }
  if (source.cluster===1 && source.attribute===0x003e && type===0x1b) {
    for (let bit=0;bit<32;bit++) values.push(2**bit);
  }
  return [...new Set(values)].map(value => {
    const wire = Buffer.alloc(size);
    if (signed) wire.writeIntLE(value,0,size);
    else wire.writeUIntLE(value,0,size);
    return {value,wire};
  });
}

// Exercise every combination of the 12 alarm bits, every ignored bit by
// itself, and all ignored bits together with clear and set alarms.
export function legacyBatteryAlarmValues() {
  const bits=[0,1,2,3,10,11,12,13,20,21,22,23];
  const alarms=Array.from({length:1<<bits.length},(_,value)=>
    bits.reduce((raw,bit,index)=>raw | ((value>>index & 1)<<bit),0));
  const ignored=Array.from({length:32},(_,bit)=>bit)
    .filter(bit=>!bits.includes(bit)).map(bit=>(2**bit)>>>0);
  return [...alarms,...ignored,(~0x00f03c0f)>>>0,0xffffffff];
}

function wireAttribute(source, wire, readResponse) {
  const manufacturer = source.manufacturer;
  return [manufacturer == null ? 0x18 : 0x1c,
    ...(manufacturer == null ? [] : [manufacturer&255,manufacturer>>8]),
    0,readResponse ? 1 : 0x0a,source.attribute&255,source.attribute>>8,
    ...(readResponse ? [0] : []),source.data_type,...wire];
}

function outboundValues(expose) {
  switch (expose.type) {
    case "binary": return [expose.value_on, expose.value_off, expose.value_toggle].filter(value=>value !== undefined);
    case "enum": return expose.values ?? [];
    case "numeric": {
      const min = expose.value_min ?? -1, max = expose.value_max ?? 100;
      const step = expose.value_step ?? 1;
      const middle = expose.value_step === undefined ? (min+max)/2 : min+Math.floor((max-min)/(2*step))*step;
      return [...new Set([min,max, Number(middle.toFixed(8)),...(min <= 0 && max >= 0 ? [0] : [])])];
    }
    default: return [];
  }
}

export const expandedTuyaWriteLimit = 100_001;
const expandedTuyaProfileLimit = 350_000;

export function tuyaSteppedWrites(expose, limit=2049) {
  const {value_min:min,value_max:max,value_step:step}=expose;
  if (expose.type!=="numeric" || ![min,max,step].every(Number.isFinite) || min>max || step<=0) return [];
  // Build the declared decimal grid exactly. An oversized grid still gets
  // sample cases, but cannot qualify as exhaustive.
  const scale=[1,10,100,1000,10000,100000,1000000].find(scale=>[min,max,step].every(value=>{
    const integer=Math.round(value*scale);
    return Number.isSafeInteger(integer) && integer/scale===value;
  }));
  if (scale===undefined) return [];
  const [first,last,stride]=[min,max,step].map(value=>Math.round(value*scale));
  const span=last-first;
  if (!Number.isSafeInteger(span)) return [];
  const count=Math.floor(span/stride)+1;
  if (count+Number(span%stride!==0)>limit) return [];
  const values=Array.from({length:count},(_,i)=>(first+i*stride)/scale);
  if (span%stride!==0) values.push(max);
  return values;
}

// A raw or scaled numeric converter maps each step to a 32-bit integer DP.
// The Expose may omit its step, but the finite wire domain is still testable.
export function tuyaRawIntegerWrites(expose, limit, multiplier=1) {
  const {value_min:min,value_max:max,value_step:step}=expose;
  if (step!==undefined || ![1,10,100].includes(multiplier) ||
      !Number.isFinite(min) || !Number.isFinite(max) ||
      !Number.isSafeInteger(min*multiplier) || !Number.isSafeInteger(max*multiplier) ||
      min<0 || max*multiplier>0x7fffffff) return [];
  return tuyaSteppedWrites({...expose,value_step:1/multiplier},limit);
}

export function buildCases(profile, mapped, schema, deviceType, Zcl, standard, {customClusters={},philipsLight, tuyaWireMultiplier, tuyaSigned8Converter, legacyIasOccupancy, hiddenTuyaFeatures=[], expandPhilips=true, ikeaRestore=false}={}) {
  const inbound = [], outbound = [], expandedTuya = [];
  let expandedTuyaRemaining = expandedTuyaProfileLimit;
  const {model,manufacturer,endpoints:topology} = profile;
  const base = {model,manufacturer,topology,deviceType,catalogAudit:true,generated:true,firmware:profile.firmware ?? undefined};
  const mqttNames = model==="TRVZB" ? {...properties,temperature:"local_temperature",setpoint:"occupied_heating_setpoint",
    temperature_calibration:"local_temperature_calibration",heating:"running_state"} : properties;
  const endpointMap = Object.fromEntries([...schema.features.values()].filter(f=>f.endpoint && f.endpoint_id != null)
    .map(f=>[f.endpoint,f.endpoint_id]));
  if (ikeaRestore) {
    const ep=topology[0];
    const reports=profile.configuration.filter(op=>op.kind==="report" && op.manufacturer==null &&
      Number.isSafeInteger(op.change) && op.change>=0).flatMap(op=>{
        const source=profile.features.find(({source})=>source.cluster===op.cluster && source.attribute===op.attribute &&
          source.endpoint===op.endpoint);
        const attributes=Zcl.Utils.getCluster(op.cluster).attributes;
        const attribute=Object.values(attributes).find(attr=>attr.ID===op.attribute)?.name;
        return source && attribute ? [{key:source.key,endpoint:op.endpoint,cluster:op.cluster,attribute,
          minimum_report_interval:17,maximum_report_interval:181,reportable_change:op.change}] : [];
      }).sort((a,b)=>a.key.localeCompare(b.key));
    const canSet=(...path)=>Boolean(schema.features.get(JSON.stringify([null,...path]))?.access & 2);
    const reference_state={};
    const state={};
    if (canSet("color_options","execute_if_off")) {
      reference_state.color_options={execute_if_off:true};
      state.color_options=1;
    }
    if (canSet("level_config","execute_if_off")) {
      reference_state.level_config={execute_if_off:true};
      state.execute_if_off=true;
    }
    const add=(variant,restore)=>outbound.push({...base,endpoint:ep.id,clusters:ep.in_clusters,message:{},light:false,
      domain:"ikea_lifecycle",name:`${model}/IKEA/announce/${variant}`,ikea_restore:{variant,...restore}});
    add("defaults",{state:{},reference_state:{},reports:[],reporting:{}});
    if (reports.length || Object.keys(state).length) {
      const reporting=Object.fromEntries(reports.map(({key,minimum_report_interval,maximum_report_interval,reportable_change})=>
        [key,{minimum_report_interval,maximum_report_interval,reportable_change}]));
      add("configured",{state,reference_state,reports,reporting});
      if (canSet("level_config","on_level")) {
        for (const value of ["previous",1,254]) add(`level/${value}`,{
          state:{...state,on_level:value},
          reference_state:{...reference_state,level_config:{...reference_state.level_config,on_level:value}},
          reports,reporting,
        });
      }
    }
  }
  function pushInbound(feature, source, data, input, message_type, domain, extra={}) {
    inbound.push({...base,name:`${model}/${feature.key}/EP${source.endpoint}/${message_type}/${input}`,endpoint:source.endpoint,
      cluster:source.cluster,feature:feature.key,audit_property:feature.audit_property,data,input,message_type,domain,meter_case:source.stateful || undefined,meter_factors:source.factors ?? undefined,
      ...(source.cluster === 0x0300 && source.attribute === 7 && {
        color_range:colorRange, temperature_domain:input === 0 || input === 0xffff ? "invalid_zcl" :
          input === 1 ? "unphysical_mired" : colorRange && (input < colorRange[0] || input > colorRange[1]) ? "outside_profile_range" : "reported_mired",
      }), ...extra});
  }
  const sceneSwitch = profile.tuya_switch_channels>0 || profile.features.some(f=>f.source.tuya_scene);
  const zclSources = new Map();
  for (const converter of mapped.fromZigbee) {
    try {
      const id = Zcl.Utils.getCluster(converter.cluster,undefined,customClusters).ID;
      const types = zclSources.get(id) ?? new Set();
      for (const type of Array.isArray(converter.type) ? converter.type : [converter.type]) types.add(type);
      zclSources.set(id,types);
    } catch { /* named private clusters are covered only by explicit fixtures */ }
  }
  if (profile.legacy_tuya_relay) {
    const channels = profile.features.filter(f=>f.source.kind==="tuya" && f.source.dp_type===1);
    const bool = (field,value)=>[field.source.dp,1,0,1,value];
    for (const [index,field] of channels.entries()) {
      const next = channels[(index+1)%channels.length];
      for (const [type,command] of tuyaReportTypes) {
        const handled=zclSources.get(0xef00)?.has(type);
        for (const value of [0,1]) {
          const key=field.key==="on" ? "state" : field.key;
          pushInbound({key,audit_property:JSON.stringify([channels.length===1?null:"l"+field.source.dp,"state"])},{...field.source,cluster:0xef00},
            [0x19,0,command,0,1,...bool(field,value),...bool(next,1-value)],value,type,
            "legacy_relay_first_dp",handled?{}:{expectNoConverter:true});
        }
      }
    }
  }
  if (profile.legacy_tuya_sensor) {
    const [first, second] = profile.features.filter(({source})=>source.kind==="tuya" && source.dp_type===2);
    if (first && second) {
      const encode = ({source}, value)=>[source.dp,2,0,4,0,0,0,value];
      for (const [type,command] of tuyaReportTypes) {
        if (!zclSources.get(0xef00)?.has(type)) continue;
        for (const [a,b] of [[first,second],[second,first]]) {
          pushInbound({key:a.key},{...a.source,cluster:0xef00},
            [0x19,0,command,0,1,...encode(a,125),...encode(b,75)],"two_datapoints",type,"legacy_tuya_first_datapoint");
        }
      }
    }
  }
  if (sceneSwitch && mapped.fromZigbee.some(f=>f.cluster==="manuSpecificTuya4")) {
    const channels=profile.tuya_switch_channels || profile.inching_channels;
    assert.ok(channels>=1 && channels<=6);
    const registered=zclSources.has(0xe000);
    const source={endpoint:1,cluster:0xe000,attribute:0xd003,data_type:0x42};
    const optional=topology.map(ep=>ep.id===1 ? {...ep,in_clusters:[...new Set([...ep.in_clusters,0xe000])]} : ep);
    const groups=[];
    for (let i=0;i<channels;i++) {
      for (const enabled of [0,1]) for (const secs of [0,1,127,128,255,256,32768,65535])
        groups.push([[(i===0?0:2**i)+enabled,secs]]);
    }
    if (channels>1)
      groups.push(Array.from({length:channels},(_,i)=>[(i===0?0:2**i)+(i%2),257+i]).reverse());
    for (const type of ["attributeReport","readResponse"]) for (const group of groups) {
      const ascii=Buffer.from(Buffer.from(group.flatMap(([tag,secs])=>[tag,secs>>8,secs&255])).toString("base64"));
      const frame=wireAttribute(source,[ascii.length,...ascii],type==="readResponse");
      pushInbound({key:"inching_control_set"},source,frame,ascii.toString(),type,
        registered?"tuya_inching_report":"tuya_unregistered_inching",{topology:optional,expectNoConverter:!registered});
      if (!registered) pushInbound({key:"inching_control_set"},source,frame.slice(),ascii.toString(),type,
        "tuya_inching_codec",{topology:optional,isolated_inching_codec:channels,
          name:model+"/codec/"+type+"/"+ascii.toString()});
    }
  }
  // Test the optional MCU separately. Its presence must not change the
  // ordinary switch topology, interview plan or routing of ZCL commands.
  const mcuTopology=sceneSwitch ? topology.map(ep=>ep.id===1 ?
    {...ep,in_clusters:[...new Set([...ep.in_clusters,0xef00])]} : ep) : topology;
  const tuya = mcuTopology.find(ep=>ep.in_clusters.includes(0xef00));
  if (sceneSwitch && tuya) {
    for (const [type,command] of tuyaReportTypes) {
      if (!zclSources.get(0xef00)?.has(type)) continue;
      for (const value of [0,1]) {
        // A stray DP1 report must not change a ZCL-backed switch.
        pushInbound({key:"state"},{endpoint:tuya.id,cluster:0xef00},
          [0x19,0,command,0,1,1,1,0,1,value],value,type,"scene_optional_mcu",{topology:mcuTopology});
      }
    }
  }
  if (tuya && mapped.fromZigbee.some(converter=>converter.type.includes("commandMcuVersionResponse"))) {
    for (const [application_version, version, firmware] of [[0x65,0x47],[0,0x47],[0x65,0],[0x65,0x47,"real-build"]]) {
      inbound.push({...base,topology:mcuTopology,name:`${model}/MCU firmware/${application_version}/${version}/${firmware ?? "unknown"}`,
        endpoint:tuya.id,cluster:0xef00,feature:"firmware",data:[0x19,0,0x11,2,0,version],
        application_version,firmware,message_type:"commandMcuVersionResponse",domain:"sample"});
    }
  }
  const ias = topology.find(ep=>ep.in_clusters.includes(0x0500));
  if (ias && mapped.fromZigbee.some(converter=>converter.cluster === "ssIasZone" &&
    converter.type.includes("commandStatusChangeNotification"))) {
    const occupancyContract=legacyIasOccupancy && mapped.fromZigbee.includes(legacyIasOccupancy);
    const statuses=occupancyContract ? Array.from({length:65536},(_,raw)=>raw)
      : [0,1,2,4,8,16,32,0x0100,0xffff];
    for (const status of statuses) {
      inbound.push({...base,name:`${model}/IAS notification/${status}`,endpoint:ias.id,cluster:0x0500,
        feature:"zone_status",data:[0x19,0,0,status&255,status>>8,0,23,0,0],input:status,
        message_type:"commandStatusChangeNotification",domain:occupancyContract ? "legacy_ias_occupancy_notification" : "sample"});
    }
    const power=topology.filter(ep=>ep.in_clusters.includes(1));
    const batteryLow=schema.features.get('[null,"battery_low"]');
    if (occupancyContract && power.length===1 && batteryLow?.type==="binary" &&
        mapped.fromZigbee.some(converter=>converter.cluster==="genPowerCfg")) {
      const source={endpoint:power[0].id,cluster:1,attribute:0x003e,
        data_type:Zcl.Utils.getCluster("genPowerCfg").attributes.batteryAlarmState.type};
      for (const raw of legacyBatteryAlarmValues()) {
        const bytes=Buffer.alloc(4);
        bytes.writeUInt32LE(raw);
        for (const type of ["attributeReport","readResponse"])
          pushInbound({key:"battery_low",audit_property:'[null,"battery_low"]'},source,
            wireAttribute(source,bytes,type==="readResponse"),raw,type,"legacy_ias_battery_alarm");
      }
    }
    const waterLeak=JSON.stringify([null,"water_leak"]);
    if (mapped.vendor==="IKEA" && schema.features.get(waterLeak)?.type==="binary") {
      const cluster=Zcl.Utils.getCluster("ssIasZone");
      const attribute=cluster.attributes.zoneStatus;
      const source={endpoint:ias.id,cluster:cluster.ID,attribute:attribute.ID,data_type:attribute.type};
      for (let raw=0;raw<=0xffff;raw++) {
        const bytes=[raw&0xff,raw>>8];
        for (const type of ["attributeReport","readResponse","commandStatusChangeNotification"]) {
          const data=type==="commandStatusChangeNotification" ? [0x19,0,0,...bytes,0,23,0,0] :
            wireAttribute(source,bytes,type==="readResponse");
          pushInbound({key:"water_leak",audit_property:waterLeak},source,data,raw,type,"ias_alarm1_contract");
        }
      }
    }
  }
  const colorTemp = profile.exposes.flatMap(expose=>expose.type === "light" ? expose.features : [])
    .find(expose=>expose.property === "color_temp");
  const colorRange = colorTemp && Number.isInteger(colorTemp.value_min) && Number.isInteger(colorTemp.value_max)
    ? [colorTemp.value_min, colorTemp.value_max] : undefined;
  // Exhaust the wire enum only for simple devices where this closes a real
  // coverage gap. Larger devices still need separate light/OTA/event contracts.
  const finiteLight = [...schema.features.values()].every(feature=>["state","power_on_behavior","identify","brightness"].includes(feature.path[0]));
  // Exhaust the Philips standard-light family separately from Philips2's
  // atomic commands. Limits must agree with the resolved upstream expose.
  const referenceTemp = schema.features.get(JSON.stringify([null,"color_temp"]));
  const isPhilips=mapped.vendor==="Philips";
  const usesPhilipsLight=converter=>isPhilips && expandPhilips && !!philipsLight &&
    converter?.convertSet?.toString()===philipsLight.convertSet.toString();
  const standardTemperature=["Innr","Tuya"].includes(mapped.vendor) &&
    [standard.light_colortemp,standard.light_color_colortemp].includes(mapped.toZigbee
      .find(converter=>converter.convertSet && converter.key?.includes("color_temp")));
  const fullTemperature = (isPhilips && expandPhilips || standardTemperature || ikeaRestore) &&
    topology.filter(ep=>ep.in_clusters.includes(0x0300)).length === 1 &&
    colorRange?.[0] === referenceTemp?.value_min && colorRange?.[1] === referenceTemp?.value_max &&
    colorRange?.[0] >= 50 && colorRange[1] <= 1000;
  const alreadyGenerated = new Set();
  const hasSwitch = profile.features.some(feature=>feature.key === "on");
  const levelEndpoint = topology.filter(ep => ep.in_clusters.includes(8));
  const brightnessExpose = [...schema.features.values()].find(feature=>feature.mqtt_property === "brightness" && !feature.endpoint);
  const brightnessSet=mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes("brightness"));
  const standardBrightness = hasSwitch && levelEndpoint.length === 1 &&
    [1,undefined].includes(brightnessExpose?.value_step) && brightnessExpose?.value_max === 254 &&
    [0,1,2].includes(brightnessExpose.value_min) &&
    (brightnessSet === standard.light_onoff_brightness || usesPhilipsLight(brightnessSet) || ikeaRestore) &&
    !mapped.meta?.moveToLevelWithOnOffDisable && !mapped.meta?.omitOptionalLevelAndColorParams &&
    typeof mapped.meta?.turnsOffAtBrightness1 !== "function" &&
    (typeof mapped.meta?.noOffTransitionWhenOff !== "function" || ikeaRestore);

  for (const feature of profile.features) {
    const source = feature.source;
    if (model==="TRVZB" && feature.key==="weekly_schedule") {
      const ep=topology.find(e=>e.in_clusters.includes(513));
      for (const [bit,day] of ["sunday","monday","tuesday","wednesday","thursday","friday","saturday"].entries()) {
        const key="weekly_schedule_"+day;
        const audit_property=JSON.stringify([null,key]);
        if (!ep || !schema.features.has(audit_property)) continue;
        for (let count=1;count<=6;count++) {
          const steps=[[0,400],[1,1050],[405,2200],[720,1850],[1110,2150],[1439,3500]].slice(0,count);
          const bytes=steps.flatMap(([time,value])=>[time&255,time>>8,value&255,value>>8]);
          pushInbound({key,audit_property},{endpoint:ep.id,cluster:513},
            [0x19,0,0,count,1<<bit,1,...bytes],count,"commandGetWeeklyScheduleRsp","sonoff_week");
          const two=n=>String(n).padStart(2,"0");
          const text=steps.map(([t,v])=>two(Math.floor(t/60))+":"+two(t%60)+"/"+v/100).join(" ");
          outbound.push({...base,endpoint:ep.id,clusters:ep.in_clusters,audit_property,light:false,
            name:model+"/SET/"+key+"/"+count,message:{[key]:text},domain:"sonoff_week"});
        }
      }
    }
    if (source.kind==="hue_buttons" && mapped.model==="929003017102") {
      for (const ep of topology) {
        const send=(cluster,data,input,group)=>pushInbound(feature,{endpoint:ep.id,cluster},data,input,
          "command","hue_wall_action",group ? {group} : {});
        if (ep.in_clusters.includes(0xfc00)) {
          for (const button of [1,2]) for (const type of [0,1,2,3]) {
            send(0xfc00,[0x1d,0x0b,0x10,0,0,button,0,0,0,type,0,1,0],`button-${button}-${type}`);
          }
        }
        for (const group of [0,42]) {
          if (ep.out_clusters.includes(6)) send(6,[1,0,2],`toggle-${group}`,group);
          if (ep.out_clusters.includes(8)) {
            for (const cmd of [1,5]) for (const direction of [0,1]) for (let rate=0;rate<=255;rate++)
              send(8,[1,0,cmd,direction,rate],`move-${cmd}-${direction}-${rate}-${group}`,group);
            for (const cmd of [3,7]) send(8,[1,0,cmd],`stop-${cmd}-${group}`,group);
          }
        }
      }
    }
    if (source.kind === "remote_on_off") {
      for (const ep of topology.filter(ep=>ep.out_clusters.includes(6))) {
        if (source.tuya_scene) {
          for (let value=0;value<=255;value++) {
            pushInbound(feature,{endpoint:ep.id,cluster:6},[1,0,0xfd,value],value,"commandTuyaAction","tuya_scene");
          }
          continue;
        }
        for (const [command, payload] of [[0,[]],[1,[]],[2,[]],[0x40,[0,0]]]) {
          pushInbound(feature,{endpoint:ep.id,cluster:6},[0x01,0,command,...payload],command,"command","sample");
        }
      }
    }
    if (source.endpoint == null) continue;
    if (feature.access !== "write" && source.kind === "attribute") {
      const types = zclSources.get(source.cluster) ?? new Set();
      if (source.cluster !== 0x0500) {
        for (const msg of ["attributeReport","readResponse"].filter(type=>types.has(type))) {
          const pair = JSON.stringify([msg,source.cluster,source.attribute,source.endpoint,source.manufacturer]);
          if (alreadyGenerated.has(pair)) continue;
          alreadyGenerated.add(pair);
          if (source.cluster===6 && source.attribute===0x4001 && source.tuya_countdown) {
            for (const attribute of [0x4001,0x4002]) for (const value of [0,1,60,255,256,43199,43200]) {
              const wire=[value&255,value>>8];
              const timer={...source,attribute};
              pushInbound(feature,timer,wireAttribute(timer,wire,msg==="readResponse"),value,msg,"timer_report");
              inbound.at(-1).name+="/timer/"+attribute;
            }
          }
          const samples = source.stateful ? [0,1,97,12345].map(value=>{
            const format = integerTypes.get(source.data_type);
            if (!format) return null;
            const [size,signed] = format;
            if (value >= 2**(8*size-Number(signed))) return null;
            const wire = Buffer.alloc(size);
            if (signed) wire.writeIntLE(value,0,size);
            else wire.writeUIntLE(value,0,size);
            return {value,wire};
          }).filter(Boolean) : attributeSamples(source);
          if (model==="TRVZB" && source.cluster===513 && [0,18,41].includes(source.attribute)) {
            const values=source.attribute===41 ? [2,4,5,6,8,9,10,12,14,15,22,33,34,65,66,32768,32769] :
              [-27316,-27315,-27314,400,3500];
            for (const value of values) if (!samples.some(t=>t.value===value))
              samples.push({value,wire:[value&255,(value>>8)&255]});
          }
          if (source.cluster === 0x0300 && [7, 0x4010].includes(source.attribute)) {
            // Report the advertised physical range as positive cases. Preserve
            // wire sentinels as negative cases and keep startup's 0xffff
            // "previous" value, which has a different ZCL meaning.
            const validRange = colorRange && colorRange[0] >= 1 &&
              colorRange[1] <= 0xfeff && colorRange[0] <= colorRange[1];
            if (validRange) {
              const [min, max] = colorRange;
              const values = new Set([min, max, Math.floor((min + max) / 2),
                Math.min(max, min + 1), Math.max(min, max - 1)]);
              if (fullTemperature) for (let value=min; value<=max; value++) values.add(value);
              for (const value of values)
                if (!samples.some(sample => sample.value === value))
                  samples.push({value,wire:Buffer.from([value & 255,value >> 8])});
            }
          }
          const channelMemory = profile.tuya_switch_channels>1 && source.cluster===6 &&
            source.attribute===0x8002 && source.data_type===0x30;
          const propertyName = channelMemory ? feature.key.replace(/_l[0-9]+$/,"") : mqttNames[feature.key] ?? feature.key;
          const wireProperty = [...schema.features.values()].find(expose =>
            expose.mqtt_property === propertyName &&
            (expose.endpoint == null || endpointMap[expose.endpoint] === source.endpoint));
          const powerOn = wireProperty?.path[0] === "power_on_behavior" && source.cluster === 6 &&
            source.attribute === 0x4003 && !source.manufacturer && [0x20,0x30].includes(source.data_type);
          const brightness = wireProperty?.path[0] === "brightness" && source.cluster === 8 &&
            source.attribute === 0 && source.data_type === 0x20 && !source.manufacturer;
          const extendedPowerOn = ["Philips","IKEA","Innr"].includes(mapped.vendor) && powerOn && wireProperty.type === "enum";
          const ikeaBrightness = mapped.vendor==="IKEA" && brightness && levelEndpoint.length===1;
          const wallMode = mapped.model==="929003017102" && wireProperty?.mqtt_property==="device_mode" &&
            source.cluster===0 && source.attribute===0x34 && source.data_type===0x30 && source.manufacturer===0x100b;
          const valveByte = model==="TRVZB" && wireProperty && source.endpoint===1 &&
            ((source.cluster===0xfc11 && [0x18,0x20,0x30].includes(source.data_type)) ||
             (source.cluster===513 && source.attribute===28 && source.data_type===0x30));
          const sceneEnum = sceneSwitch && source.data_type===0x30 && wireProperty &&
            (source.cluster===6 && [0x5000,0x8001,0x8002].includes(source.attribute) ||
             source.cluster===0xe001 && [0xd010,0xd020,0xd030].includes(source.attribute));
          const exhaustive = sceneEnum || valveByte || wallMode || (finiteLight || standardBrightness) && (powerOn || brightness) || extendedPowerOn || ikeaBrightness;
          const zclBattery = wireProperty?.mqtt_property==="battery" && wireProperty.endpoint==null &&
            source.cluster===1 && source.attribute===0x21 && source.data_type===0x20 &&
            source.manufacturer==null && mapped.meta?.battery?.voltageToPercentage==null &&
            !mapped.meta?.battery?.dontDividePercentage;
          const booleanSource = source.data_type === 0x10;
          const inputs = exhaustive || zclBattery ? Array.from({length:256},(_,value)=>({value,wire:[value]})) : samples;
          for (const {value,wire} of inputs) {
            const inputFeature = sceneEnum || zclBattery || (model==="TRVZB" && wireProperty && mqttNames[feature.key]) ? {...feature,key:wireProperty.mqtt_property,
              audit_property:JSON.stringify([wireProperty.endpoint,...wireProperty.path])} :
              exhaustive ? {...feature,key:wireProperty.mqtt_property} : feature;
            pushInbound(inputFeature,source,
              wireAttribute(source,wire,msg === "readResponse"),value,msg,sceneEnum ? "tuya_scene_enum" : zclBattery ? "zcl_battery_percent" : fullTemperature && source.cluster===0x0300 && [7,0x4010].includes(source.attribute) ? "temperature_wire" : exhaustive ? "uint8_complete" : booleanSource ? "boolean" : "sample");
          }
          if (mapped.vendor==="Innr" && [0x0702,0x0b04].includes(source.cluster) &&
              [0x21,0x25,0x29].includes(source.data_type) && wireProperty && !wireProperty.endpoint) {
            const [size,signed]=integerTypes.get(source.data_type);
            const max=2**(size*8-Number(signed))-1;
            const rawValues=signed ? [-max,-257,-1,0,1,257,max] : [0,1,257,max-1];
            const variants=source.factors ? [["one",1,1],["fractional",3,8],["unknown",3,null],["zero",3,0]] :
              [["fixed",null,null]];
            for (const [label,numerator,denominator] of variants)
              for (const value of label==="zero" || label==="unknown" ? [257] : rawValues) {
                const wire=Buffer.alloc(size);
                if (signed) wire.writeIntLE(value,0,size);
                else wire.writeUIntLE(value,0,size);
                pushInbound({...feature,key:wireProperty.mqtt_property,
                  audit_property:JSON.stringify([null,...wireProperty.path])},source,
                  wireAttribute(source,wire,msg==="readResponse"),value,msg,"meter_contract");
                const fixture=inbound.at(-1);
                fixture.name+=`/meter/${label}`;
                fixture.meter_variant=label;
                fixture.meter_data_type=source.data_type;
                if (source.factors) fixture.meter_override=Object.fromEntries([[source.factors[0],numerator],
                  ...(denominator===null ? [] : [[source.factors[1],denominator]])]);
              }
          }
        }
      }
    }
    const field = mqttNames[feature.key] ?? feature.key;
    const candidates = [...schema.features.entries()].filter(([,expose])=>expose.path.length === 1 &&
      (expose.mqtt_property === field || expose.endpoint && field === `${expose.path[0]}_${expose.endpoint}`) &&
      (expose.endpoint == null || endpointMap[expose.endpoint] === source.endpoint || source.kind === "tuya"));
    const signed8Converter=tuyaSigned8Converter && mapped.meta?.tuyaDatapoints?.some(([dp,key,converter])=>
      dp===source.dp && key===feature.key && converter===tuyaSigned8Converter);
    const signed8 = expose => Boolean(signed8Converter && source.dp_type===2 && expose.type==="numeric" &&
      expose.mqtt_property===feature.key && expose.value_min===-128 && expose.value_max===127 &&
      expose.value_step===1 && (expose.access & 1));
    if (!candidates.some(([,expose])=>signed8(expose)) && feature.access !== "write" && source.kind === "tuya" && [1,2,4].includes(source.dp_type)) {
      const dpSource = {...source,cluster:0xef00};
      const values = source.dp_type === 1 ? [0,1] : source.dp_type === 4 ? [0,1,2,255] : [0,1,125,-125,65535];
      for (const value of values) {
        const payload = Buffer.alloc(source.dp_type === 2 ? 4 : 1);
        if (source.dp_type === 2) payload.writeInt32BE(value);
        else payload[0] = value;
        pushInbound(feature,dpSource,[0x19,0,1,0,1,source.dp,source.dp_type,0,payload.length,...payload],value,"commandDataResponse","sample");
      }
    }
    if (source.kind==="tuya" && !source.text && feature.access!=="write") {
      const inboundExposes = [...candidates.filter(([,expose])=>expose.access&1),
        ...hiddenTuyaFeatures.filter(([,expose])=>expose.mqtt_property===feature.key)];
      for (const [id,expose] of inboundExposes) {
        for (const [messageType,command] of tuyaReportTypes) {
          const upstreamHandlesReport = zclSources.get(0xef00)?.has(messageType);
          if (!upstreamHandlesReport && !profile.legacy_tuya_sensor && !profile.legacy_tuya_relay) continue;
          const values=tuyaWireValues(source.dp_type,expose.type,profile.legacy_tuya_sensor,signed8(expose));
          if (profile.legacy_tuya_sensor && expose.mqtt_property==="pm25" && source.dp===2 && source.dp_type===2) {
            const existing=new Set(values);
            for (let raw=0;raw<=1000;raw++) if (!existing.has(raw)) values.push(raw);
          }
          for (const value of values) {
            const bytes=Buffer.alloc(source.dp_type===2 ? 4 : 1);
            if (source.dp_type===2) bytes.writeInt32BE(value); else bytes[0]=value;
            pushInbound({key:expose.mqtt_property,audit_property:id},{...source,cluster:0xef00},
              [0x19,0,command,0,1,source.dp,source.dp_type,0,bytes.length,...bytes],value,messageType,
              upstreamHandlesReport ? "tuya_dp_wire" : "legacy_tuya_ignored_report",
              upstreamHandlesReport ? {tuya_signed8:signed8(expose) || undefined,
                tuya_strict_binary:source.strict_binary_lookup ?? undefined} : {expectNoConverter:true});
          }
        }
      }
    }
    for (const [property, expose] of candidates) {
      const key = expose.mqtt_property;
      const common = {...base,endpoint:source.endpoint,clusters:topology.find(ep=>ep.id===source.endpoint).in_clusters,
        audit_property:property,channel:expose.endpoint ?? undefined};
      if (expose.access & 4) {
        const read = {...common,name:`${model}/GET/${key}`,read_key:key,message:{},light:false,
          domain:"get",cached_meter_factors:source.stateful || undefined};
        if (source.tuya_single_relay && key==="state") {
          outbound.push({...read,tuya_relay_query:"unknown"},
            {...read,name:`${read.name}/cached`,tuya_relay_query:"cached",tuya_relay_state:false});
        } else {
          outbound.push(read);
        }
      }
      if (expose.access & 2 && feature.access !== "read") {
        if (!["attribute","tuya","command"].includes(source.kind)) continue;
        const light = !expose.endpoint && source.kind !== "tuya" && (source.light_effect || hasSwitch && ["state","brightness","color_temp"].includes(expose.path[0]));
        const isTemperature = ["color_temp","color_temp_startup"].includes(expose.path[0]);
        const referenceSet = mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes(expose.path[0]));
        if (isTemperature && !expose.endpoint && (!isPhilips || expandPhilips) &&
            !mapped.meta?.omitOptionalLevelAndColorParams && source.cluster === 0x0300 &&
            ([standard.light_colortemp,standard.light_color_colortemp,standard.light_colortemp_startup].includes(referenceSet) ||
              usesPhilipsLight(referenceSet) || ikeaRestore) &&
            referenceSet && colorRange?.[0] >= 50 && colorRange[1] <= 1000) {
          addStandardColorWrites(outbound,common,expose,profile,colorRange,fullTemperature);
        }
        const values = outboundValues(expose);
        // Upstream installs one switch_mode writer per channel, all with
        // the same key. Keep the normal first-match checks and also invoke
        // every additional writer against its declared endpoint.
        if (sceneSwitch && expose.path[0]==="switch_mode" && expose.endpoint) {
          const writers=mapped.toZigbee.map((c,index)=>({c,index}))
            .filter(({c})=>c.key?.includes("switch_mode"));
          const target=writers[source.endpoint-1];
          if (writers.length>1 && source.endpoint>1 && target) {
            const extra={...common,light:false,reference_writer:target.index};
            if (expose.access & 4) outbound.push({...extra,name:model+"/GET/"+key+"/channel",message:{},read_key:key,domain:"channel_get"});
            for (const value of values) outbound.push({...extra,name:model+"/SET/"+key+"/channel/"+value,
              message:{[key]:value},domain:"channel_set"});
          }
        }
        if (source.cluster===6 && source.attribute===0x4001 && source.tuya_countdown) {
          for (const value of [-1,0.5,1,60,255,256,43199,43201,65535]) {
            outbound.push({...common,light:false,name:model+"/SET/"+key+"/timer/"+value,
              message:{[key]:value},domain:"timer_write"});
          }
        }
        if (mapped.vendor==="SONOFF" && source.kind==="attribute" && [513,0xfc11].includes(source.cluster)) {
          for (const value of tuyaSteppedWrites(expose)) {
            outbound.push({...common,light:false,name:model+"/SET/"+key+"/grid/"+value,
              message:{[key]:value},domain:"sonoff_grid"});
          }
        }
        if (source.kind==="tuya" && source.dp_type===2 && expose.type==="numeric") {
          const referenceConverter = expose.value_step===undefined &&
            mapped.meta?.tuyaDatapoints?.find(([dp,name])=>dp===source.dp && name===key)?.[2];
          const multiplier = referenceConverter && tuyaWireMultiplier?.(referenceConverter);
          const standardValues = tuyaSteppedWrites(expose);
          const expanded = !standardValues.length;
          const values = multiplier ? tuyaRawIntegerWrites(expose, expandedTuyaWriteLimit, multiplier)
            : expanded ? tuyaSteppedWrites(expose, expandedTuyaWriteLimit) : standardValues;
          const exceedsProfileBudget = expanded && values.length>expandedTuyaRemaining;
          const tested = exceedsProfileBudget ? [] : values;
          if (expanded) {
            expandedTuyaRemaining -= tested.length;
            expandedTuya.push({property,direction:"set",endpoint:source.endpoint,dp:source.dp,
              data_type:source.dp_type,generated:tested.length,
              ...(multiplier && {wire_domain:"raw_integer",wire_multiplier:multiplier}),
              ...(tested.length===0 && {reason:exceedsProfileBudget ? "Profile expansion budget exceeded" :
                expose.value_step==null ? "The reference exposes no discrete step" :
                  "Unbounded, oversized or unsupported decimal grid"})});
          }
          for (const value of tested) {
            outbound.push({...common,light:false,tuya_dp:source.dp,
              name:`${model}/SET/${key}/step/${value}`,message:{[key]:value},domain:"tuya_stepped_write"});
          }
        }
        if (isTemperature) {
          values.push(...(expose.presets ?? []).map(({name})=>name));
          if (expose.path[0] === "color_temp_startup") values.push(65535);
        } else if (source.kind==="tuya") {
          for (const {value} of expose.presets ?? []) if (typeof value==="number" && !values.includes(value)) values.push(value);
        }
        if (standardBrightness && light && key === "brightness" && source.endpoint === levelEndpoint[0].id) {
          const add = (label,message,options={})=>outbound.push({...common,light,message,...options,
            name:`${model}/SET/brightness/${label}`,domain:"brightness_contract",brightness_case:label});
          for (const initial_off of [false,true]) {
            const initial = initial_off ? "off" : "on";
            for (let value=0; value<256; value++)
              add(`${initial}/${value}`,{brightness:value},{initial_off});
            add(`${initial}/declared-min`,{brightness:expose.value_min},{initial_off});
            for (const [label, message] of [
              ["preserve-zero",{state:null,brightness:0}],
              ["preserve",{state:null,brightness:128}],
              ["force-on-zero",{state:"ON",brightness:0}],
              ["force-off",{state:"OFF",brightness:128}],
              ["force-off-fade",{state:"OFF",brightness:128,transition:1.25}],
              ["toggle",{state:"TOGGLE",brightness:128}],
              ["zero-transition",{brightness:254,transition:0}],
              ["fractional",{brightness:128.75,transition:0.15}],
              ["max-transition",{brightness:254,transition:6553.5}],
              ["percent",{brightness_percent:50}],
            ]) add(`${initial}/${label}`,message,{initial_off});
          }
          add("option",{brightness:150},{transition_option:2.25,web_brightness:150});
          add("restore",{state:"ON",transition:1.3},
            {initial_brightness:175,prior_message:{state:"OFF",transition:2},on_level:255});
          add("fixed-on-level",{state:"ON",transition:1.3},{initial_off:true,on_level:72});
          for (const [label,message] of [
            ["negative-level",{brightness:-1}],["level-overflow",{brightness:256}],
            ["non-numeric",{brightness:"invalid"}],["negative-transition",{brightness:150,transition:-1}],
            ["transition-overflow",{brightness:150,transition:6553.6}],
          ]) add(label,message);
        }
        for (const value of values) {
          const relayDp = source.kind==="tuya" && source.dp_type===1 && (expose.endpoint || source.tuya_single_relay) &&
            expose.type==="binary" && expose.path[0]==="state" ? source.dp : undefined;
          if (relayDp !== undefined && value === "TOGGLE") {
            for (const [scenario, state] of [["unknown",undefined],["on",true],["off",false]]) {
              outbound.push({...common,name:`${model}/SET/${key}/TOGGLE/${scenario}`,message:{[key]:value},
                light:false,domain:"finite",tuya_dp:relayDp,tuya_toggle_case:scenario,tuya_relay_state:state});
            }
            continue;
          }
          outbound.push({...common,color_range:isTemperature ? colorRange : undefined,name:`${model}/SET/${key}/${JSON.stringify(value)}`,message:{[key]:value},light,
            domain:["enum","binary"].includes(expose.type) ? "finite" : "sample",
            ...(relayDp !== undefined && {tuya_dp:relayDp})});
        }
      }
    }
  }
  for (const [key,cluster,values] of [
    ["level_config",8,[{execute_if_off:false},{execute_if_off:true},
      ...["minimum","previous",1,123,254].map(current_level_startup=>({current_level_startup}))]],
    ["color_options",0x0300,[{execute_if_off:false},{execute_if_off:true}]],
  ]) {
    const id = JSON.stringify([null,key]);
    const ep = topology.find(ep=>ep.in_clusters.includes(cluster));
    if (!ep || !schema.features.has(id) || !profile.exposes.some(expose=>expose.property === key && expose.type === "composite")) continue;
    const common = {...base,endpoint:ep.id,clusters:ep.in_clusters,audit_property:id,light:false};
    outbound.push({...common,name:`${model}/GET/${key}`,read_key:key,message:{},domain:"get"});
    for (const value of values)
      outbound.push({...common,name:`${model}/SET/${key}/${JSON.stringify(value)}`,message:{[key]:value},domain:"sample"});
    if (!ikeaRestore) continue;
    const children=[...schema.features.values()].filter(feature=>feature.path.length===2 && feature.path[0]===key && !feature.endpoint);
    for (const child of children) {
      const field=child.path[1];
      const sourceKey=key==="color_options" ? key : field;
      const colorOptions=Zcl.Utils.getCluster(0x0300).attributes.options;
      const source=profile.features.find(feature=>feature.key===sourceKey && feature.source.cluster===cluster)?.source ??
        (key==="color_options" && field==="execute_if_off" && {endpoint:ep.id,cluster,attribute:colorOptions.ID,data_type:colorOptions.type});
      if (!source || ![0x18,0x20,0x30].includes(source.data_type)) continue;
      for (const type of ["attributeReport","readResponse"])
        for (let raw=0;raw<256;raw++) {
          pushInbound({key,audit_property:id},source,wireAttribute(source,[raw],type==="readResponse"),
            raw,type,"ikea_config_wire");
          inbound.at(-1).config_child=field;
          inbound.at(-1).name+=`/${field}`;
        }
      if (!(child.access&2)) continue;
      const inputs=child.type==="binary" ? [child.value_on,child.value_off] :
        child.type==="numeric" && Number.isInteger(child.value_min) && Number.isInteger(child.value_max) &&
        child.value_min>=0 && child.value_max<=255 ?
          [...Array.from({length:child.value_max-child.value_min+1},(_,i)=>i+child.value_min),
            ...(child.presets??[]).map(preset=>preset.value)] : [];
      for (const value of inputs)
        outbound.push({...common,name:`${model}/SET/${key}/${field}/${value}`,
          message:{[key]:{[field]:value}},domain:"ikea_config_wire",config_child:field});
    }
  }

  const startupConverter = mapped.vendor === "Philips" &&
    mapped.toZigbee.some(converter=>converter.convertSet && converter.key?.includes("hue_power_on_behavior"));
  if (startupConverter) {
    const ep = topology.find(ep=>ep.in_clusters.includes(6) && ep.in_clusters.includes(8));
    if (ep) {
      const fields = [...schema.features.values()].filter(feature=>feature.endpoint == null);
      const ct = fields.find(feature=>feature.mqtt_property === "color_temp_startup" && feature.access & 2);
      const xy = fields.some(feature=>feature.path[0] === "color/color_xy" && feature.access & 2);
      const capabilities = (ct ? 0x10 : 0) | (xy ? 0x08 : 0);
      const variants = [
        ["off", "off", {}], ["on", "on", {}], ["default", "default", {}], ["recover", "recover", {}],
        ...[0,1,254,255].map(level=>[`brightness/${level}`,"on",{hue_power_on_brightness:level}]),
      ];
      if (ct) for (const value of new Set([ct.value_min,ct.value_max].filter(Number.isInteger)))
        variants.push([`temperature/${value}`,"on",{hue_power_on_color_temperature:value}]);
      if (xy) variants.push(["xy","on",{hue_power_on_color:"#663399"}]);
      if (xy && ct && Number.isInteger(ct.value_min)) variants.push(["conflicting-color","on",{
        hue_power_on_color:"#663399",hue_power_on_color_temperature:ct.value_min,
      }]);
      for (const [label,mode,settings] of variants) outbound.push({...base,endpoint:ep.id,clusters:ep.in_clusters,
        name:`${model}/Philips startup/${label}`,domain:"philips_startup",light:false,
        message:{hue_power_on_behavior:mode,...settings},philips_power_capabilities:capabilities});
    }
  }

  const philips2 = topology.find(ep=>ep.in_clusters.includes(0xfc03))?.id;
  const hasPhilips2Converter = mapped.fromZigbee.some(item=>item.cluster === "manuSpecificPhilips2");
  if (philips2 != null && hasPhilips2Converter) {
    const source = {endpoint:philips2,cluster:0xfc03,attribute:2,manufacturer:0x100b,data_type:0x41};
    for (const [label,blob] of [
      ["on and brightness",[3,0,1,200]],
      ["color temperature",[4,0,250,0]],
      ["XY",[8,0,102,102,205,76]],
      ["effect and speed",[0xa0,0,1,128]],
      ["effect stopped",[0x20,0,0]],
      ["speed zero",[0x80,0,0]],
      ["speed max",[0x80,0,255]],
    ]) {
      for (const type of ["attributeReport","readResponse"]) {
        pushInbound({key:"philips_raw"},source,wireAttribute(source,[blob.length,...blob],type === "readResponse"),label,type,"sample");
      }
    }
    if (expandPhilips) {
      const features = [...schema.features.values()];
      const inputFields = [
        ["state",1,[0,1]],
        ["brightness",2,Array.from({length:256},(_,raw)=>raw)],
        ["effect",0x20,Array.from({length:256},(_,raw)=>raw)],
        ["effect_speed",0x80,Array.from({length:256},(_,raw)=>raw)],
      ];
      if (fullTemperature) {
        const [min,max]=colorRange;
        const inputs=new Set([0,1,0xffff,...Array.from({length:max-min+1},(_,i)=>min+i)]);
        for (const type of ["attributeReport","readResponse"]) for (const raw of inputs)
          pushInbound({key:"color_temp"},source,wireAttribute(source,[4,4,0,raw&255,raw>>8],type==="readResponse"),
            raw,type,"philips2_temperature_wire");
      }
      for (const [key,flag,inputs] of inputFields) {
        if (!features.some(expose=>expose.mqtt_property===key && !expose.endpoint && (expose.access&1))) continue;
        for (const type of ["attributeReport","readResponse"]) for (const raw of inputs) {
          pushInbound({key},source,wireAttribute(source,[3,flag,0,raw],type==="readResponse"),
            raw,type,"philips2_wire");
        }
      }
    }
    if (isPhilips && expandPhilips) {
      const xy=JSON.stringify([null,"color/color_xy"]);
      if (schema.features.get(xy)?.access & 1) {
        for (const type of ["attributeReport","readResponse"]) {
          for (const [label,x,y] of [["zero",0,0],["x-max",65535,0],["y-max",0,65535],["mixed",257,64249]]) {
            const blob=[6,8,0,x&255,x>>8,y&255,y>>8];
            pushInbound({key:"color_xy",audit_property:xy},source,
              wireAttribute(source,blob,type==="readResponse"),label,type,"philips_color_state");
            inbound.at(-1).color_case=`philips2/${label}`;
            inbound.at(-1).color_raw=[x,y];
          }
        }
      }
    }
    const clusters = topology.find(ep=>ep.id === philips2).in_clusters;
    for (const [key,values] of [
      ["effect_speed",expandPhilips ? [-1,2,"bad",...Array.from({length:256},(_,raw)=>raw/255)] : [-1,0,0.5,1,2,"bad"]],
      ["effect_color",["#ff4400",{x:0.61,y:0.3},{hue:30,saturation:80},"not-a-color"]],
    ]) {
      const id = JSON.stringify([null,key]);
      if (!schema.features.has(id)) continue;
      const effectModes=key==="effect_color" ? [undefined,"candle"] : [undefined];
      const testValues=key==="effect_color" && expandPhilips ? [...values,"#000000","#ffffff","#ff0000","#00ff00",
        "#0000ff",{r:36,g:94,b:201},{x:0,y:0},{x:1,y:1},{hue:0,saturation:100},{hue:359,saturation:50}] : values;
      if (key==="effect_color" && expandPhilips) {
        effectModes.push("none","unknown_0xfe");
        const effect=schema.features.get(JSON.stringify([null,"effect"]));
        for (const mode of effect?.values ?? []) if (!effectModes.includes(mode)) effectModes.push(mode);
      }
      for (const initialEffect of effectModes) {
        for (const value of testValues) {
          outbound.push({...base,endpoint:philips2,clusters,audit_property:id,domain:expandPhilips ? (key==="effect_speed" ? "philips2_speed_write" : "philips2_color_write") : "sample",light:false,
            philips_options:{},initial_effect:initialEffect,
            name:`${model}/Philips2/SET/${key}/${JSON.stringify(value)}/${initialEffect ?? "unset"}`,message:{[key]:value}});
        }
      }
    }
    const gradient = JSON.stringify([null,"gradient"]);
    if (schema.features.has(gradient) && profile.exposes.some(expose=>expose.property === "gradient")) {
      for (const key of ["gradient","gradient_style"]) {
        outbound.push({...base,endpoint:philips2,clusters,audit_property:JSON.stringify([null,key]),light:false,
          domain:"get",name:`${model}/GET/${key}`,read_key:key,message:{}});
      }
      const colors = ["#ff0000","#00ff00","#0000ff"];
      const gradientCase = (key,label,message,options={}) => {
        const id = JSON.stringify([null,key]);
        if (!(schema.features.get(id)?.access & 2)) return;
        outbound.push({...base,endpoint:philips2,clusters,audit_property:id,light:false,
          domain:key === "gradient_scene" ? "finite" : "philips_gradient_set",
          gradient_case:label,name:`${model}/SET/${key}/${label}`,message,...options});
      };
      const styles = ["linear","scattered","mirrored"];
      const palette = [...colors,"#112233","#fedcba","#ff9900","#cc00cc","#ffffff","#000000"];
      for (const [styleCode,style] of styles.entries()) {
        gradientCase("gradient_style",`cached/${style}`,{gradient_style:style},{initial_gradient:colors});
        gradientCase("gradient_style",`combined/${style}`,{gradient:colors,gradient_style:style});
        for (let count=1;count<=9;count++) {
          gradientCase("gradient",`${style}/${count}`,{
            gradient:palette.slice(0,count),gradient_style:style,transition:count===1 ? 0 : 1.7,
          });
          // Philips2 stores each point as a pair of packed 12-bit XY values.
          const points = Array.from({length:count},(_,i)=>[0x80+i,0x5a,0x70+i]).flat();
          const blob = [0x40,0x01,4+3*count,count<<4,styleCode*2,0,0,...points,31,248];
          for (const type of ["attributeReport","readResponse"]) {
            for (const key of ["gradient","gradient_style"]) {
              pushInbound({key,audit_property:JSON.stringify([null,key])},source,
                wireAttribute(source,[blob.length,...blob],type==="readResponse"),
                `${style}/${count}`,type,"philips_gradient_state");
            }
          }
        }
      }
      gradientCase("gradient","default-style",{gradient:colors});
      gradientCase("gradient","empty",{gradient:[]});
      gradientCase("gradient","too-many",{gradient:[...palette,colors[0]]});
      gradientCase("gradient","invalid-hex",{gradient:["#invalid"]});
      gradientCase("gradient_style","invalid-style",{gradient_style:"unknown"},{initial_gradient:colors});
      for (const key of ["gradient_scale","gradient_offset"]) {
        for (let raw=0;raw<=248;raw++) {
          gradientCase(key,`wire/${raw}`,{[key]:raw/8},{philips_options:{}});
        }
        gradientCase(key,"combined",{gradient_scale:1.125,gradient_offset:30.875},{philips_options:{}});
        gradientCase(key,"native-light",{
          state:"ON",brightness:120,color:{x:0.35,y:0.36},gradient_scale:2.5,gradient_offset:0.125,transition:1.7,
        },{philips_options:{hue_native_control:true},capture_mqtt:true});
        gradientCase(key,"native-effect",{effect:"candle",effect_speed:0.5,gradient_scale:2.5,gradient_offset:0.125},
          {philips_options:{hue_native_control:true},capture_mqtt:true});
      }
      for (const scene of schema.features.get(JSON.stringify([null,"gradient_scene"]))?.values ?? [])
        gradientCase("gradient_scene",scene,{gradient_scene:scene});
      gradientCase("gradient_scene","invalid-scene",{gradient_scene:"unknown"});
    }
    const effect = JSON.stringify([null,"effect"]);
    if (schema.features.has(effect)) {
      outbound.push({...base,endpoint:philips2,clusters,audit_property:effect,domain:"sample",light:false,
        philips_effect_only:true,name:`${model}/Philips2/effect with speed`,message:{effect:"candle",effect_speed:0.5}});
    }
  }
  const shapes = [...schema.features.values()];
  const color = topology.find(ep=>ep.in_clusters.includes(0x0300));
  const colorTypes = zclSources.get(0x0300);
  if (color && colorTypes?.has("attributeReport")) {
    const expectedXY = shapes.find(expose=>expose.path[0] === "color/color_xy" && !expose.endpoint);
    const expectedHS = shapes.find(expose=>expose.path[0] === "color/color_hs" && !expose.endpoint);
    const sample = (kind,mode,attributes,type="attributeReport",label,sequence) => {
      const read = type === "readResponse";
      const payload = ([id,ty,value])=>[id&255,id>>8,...(read?[0]:[]),ty,value&255,...(ty===0x21?[value>>8]:[])];
      const shape = kind==="color_xy" ? expectedXY : expectedHS;
      pushInbound({key:kind,audit_property:shape && JSON.stringify([shape.endpoint??null,...shape.path])},
        {endpoint:color.id,cluster:0x0300},
        [0x18,0,read?1:0x0a,...[ [8,0x30,mode],...attributes].flatMap(payload)],label??kind,type,"color_contract");
      if (label) inbound.at(-1).color_case=label;
      if (sequence) {
        inbound.at(-1).series=JSON.stringify([model,manufacturer,"color",label.split("/")[0]]);
        inbound.at(-1).color_sync=true;
      }
    };
    if (expectedXY) sample("color_xy",1,[[3,0x21,29491],[4,0x21,19661]]);
    if (expectedHS) sample("color_hs",0,[[0,0x20,90],[1,0x20,125]]);
    const referenceSet = mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes("color"));
    if ((!isPhilips || expandPhilips) && !mapped.meta?.omitOptionalLevelAndColorParams &&
        ([standard.light_color,standard.light_color_colortemp].includes(referenceSet) || usesPhilipsLight(referenceSet) || ikeaRestore) && referenceSet) {
      const fullColor = ["Philips","IKEA","Innr","Tuya"].includes(mapped.vendor);
      const add = (expose,label,value,transition)=>outbound.push({...base,endpoint:color.id,clusters:color.in_clusters,
        light:label!=="GET",domain:"color_contract",color_case:label,name:`${model}/${expose.path[0]}/${label}`,
        audit_property:JSON.stringify([null,...expose.path]),color_range:colorRange,
        ...(label==="GET" ? {read_key:"color",message:{}} : {message:{color:value,transition}})});
      for (const type of ["attributeReport","readResponse"].filter(type=>colorTypes.has(type))) {
        if (expectedXY) for (const [x,y] of [[0,0],[0xfeff,10],[10,0xfeff],[21845,21845]])
          sample("color_xy",1,[[3,0x21,x],[4,0x21,y]],type);
        if (expectedHS) {
          for (const [h,s] of [[0,0],[254,254],[1,253],[127,127]])
            sample("color_hs",0,[[0,0x20,h],[1,0x20,s]],type);
          if (profile.features.some(feature=>feature.source.cluster===0x0300 && feature.source.attribute===0x4000))
            sample("enhanced_hue",0,[[0,0x20,60],[0x4000,0x21,50000],[1,0x20,195]],type);
        }
      }
      if (fullColor) {
        const enhanced=profile.features.some(feature=>feature.source.cluster===0x0300 && feature.source.attribute===0x4000);
        for (const type of ["attributeReport","readResponse"].filter(type=>colorTypes.has(type))) {
          const check=(kind,mode,label,attributes,raw,sequence=false)=>{
            sample(kind,mode,attributes,type,label,sequence);
            const fixture=inbound.at(-1);
            fixture.domain="philips_color_state";
            fixture.color_raw=raw;
            if (kind!=="color_xy") fixture.color_enhanced=enhanced;
          };
          if (expectedXY?.access&1) {
            for (const [label,x,y] of [["zero",0,0],["x-max",0xfeff,0],["y-max",0,0xfeff],
              ["x-round",32767,32768],["y-round",32768,32767],["mixed",257,64249]]) {
              check("color_xy",1,`zcl/${label}`,[[3,0x21,x],[4,0x21,y]],[x,y]);
            }
            check("color_xy",1,`xy-split-${type}/seed`,[[3,0x21,21845],[4,0x21,21845]],[21845,21845],true);
            check("color_xy",1,`xy-split-${type}/x`,[[3,0x21,21000]],[21000,21845],true);
            check("color_xy",1,`xy-split-${type}/y`,[[4,0x21,23500]],[21000,23500],true);
          }
          if (expectedHS?.access&1) {
            for (const [label,hue,sat] of [["zero",0,0],["hue-max",254,0],["sat-max",0,254],
              ["midpoint",127,127],["edge",253,1],["mixed",89,196]]) {
              check("color_hs",0,`zcl/${label}`,[[0,0x20,hue],[1,0x20,sat]],[hue,sat]);
            }
            check("color_hs",0,`hs-split-${type}/seed`,[[0,0x20,64],[1,0x20,127]],[64,127],true);
            check("color_hs",0,`hs-split-${type}/hue`,[[0,0x20,91]],[91,127],true);
            check("color_hs",0,`hs-split-${type}/sat`,[[1,0x20,203]],[91,203],true);
            if (enhanced) {
              for (const [label,hue,sat] of [["zero",0,0],["max",65535,254],["mixed",50000,195]]) {
                check("enhanced_hue",0,`enhanced/${label}`,[[0,0x20,60],[0x4000,0x21,hue],[1,0x20,sat]],[hue,sat]);
              }
            }
          }
        }
      }
      if (expectedXY) {
        if (expectedXY.access&4) add(expectedXY,"GET");
        if (expectedXY.access&2) {
          add(expectedXY,"xy",{x:0.3197,y:0.4213},1.25);
          add(expectedXY,"rgb","#663399",0.15);
          add(expectedXY,"rgb-array",{r:255,g:120,b:40},2.5);
          add(expectedXY,"xy-min",{x:0,y:0},0);
          if (fullColor) {
            add(expectedXY,"xy-x-max",{x:1,y:0},6553.4);
            add(expectedXY,"xy-reserved-transition",{x:1,y:0},6553.5);
            add(expectedXY,"xy-y-max",{x:0,y:1},0.15);
            add(expectedXY,"xy-negative",{x:-0.01,y:0.4},1);
            add(expectedXY,"xy-overflow",{x:0.4,y:1.01},1);
            add(expectedXY,"rgb-invalid","#invalid",0);
            for (const [label,attrs] of [
              ["xy-sequence/seed",[[3,0x21,21845],[4,0x21,21845]]],
              ["xy-sequence/x-only",[[3,0x21,21000]]],
              ["xy-sequence/y-only",[[4,0x21,23500]]],
            ]) sample("color_xy",1,attrs,"attributeReport",label,true);
          }
        }
      }
      if (expectedHS) {
        if (expectedHS.access&4) add(expectedHS,"GET");
        if (expectedHS.access&2) {
          add(expectedHS,"hs",{hue:270,saturation:89},1.25);
          add(expectedHS,"hue",{hue:280},0.15);
          add(expectedHS,"saturation",{saturation:67},0);
          add(expectedHS,"hsv",{hue:240,saturation:77,value:43},1);
          if (fullColor) {
            add(expectedHS,"hs-min",{hue:0,saturation:0},0);
            add(expectedHS,"hs-max",{hue:360,saturation:100},6553.4);
            add(expectedHS,"hs-reserved-transition",{hue:360,saturation:100},6553.5);
            add(expectedHS,"hs-negative",{hue:-1,saturation:50},1);
            add(expectedHS,"hs-overflow",{hue:180,saturation:101},1);
          }
        }
      }
    }
  }
  return {inbound,outbound,expandedTuya};
}
