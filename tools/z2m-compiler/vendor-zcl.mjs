// Static adapters for existing native ZCL behaviors. Never execute upstream hooks.
import {createHash} from "node:crypto";
import {ts} from "../tuya-catalog/import.mjs";
import {property,standardProfile} from "./standard.mjs";
import {staticResolver} from "./static.mjs";

function check(ok, reason) {
  if (!ok) throw new Error(reason);
}

// Fail closed when imperative code changes. Descriptions and attribute
// definitions are parsed separately and are not part of the hook signatures.
function reviewed(node, digest, name) {
  check(node && createHash("sha256").update(node.getText()).digest("hex").slice(0,24) === digest,
    "review changed native hook: " + name);
}

function text(node, value, depth=0) {
  check(depth < 32,"description nesting limit");
  if (node && ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.PlusToken) {
    const a=text(node.left,value,depth+1), b=text(node.right,value,depth+1);
    return a + (a.endsWith(".") && !b.startsWith(" ") ? " " : "") + b;
  }
  const result=value(node);
  check(typeof result==="string","invalid description");
  return result.replaceAll("Zigbee2MQTT","the hub");
}

function attribute(key,label,description,kind,cluster,id,type,report,writable=false,place="card") {
  return {key,label,description,kind,place,...(writable && {writable}),
    zcl:{cluster,attribute:id,data_type:type,...(report && {report})}};
}
const battery=()=>attribute("battery","Battery","Remaining battery in %, can take up to 24 hours before reported",
  {type:"battery_half_percent"},1,33,32,{min:3600,max:21600,change:2});
function measurements() {
  return [
    attribute("temperature","Temperature","Measured temperature value",
      {type:"number",unit:"°C",divisor:100,invalid:-32768},1026,0,41,{min:30,max:1800,change:20}),
    attribute("humidity","Humidity","Measured relative humidity",
      {type:"number",unit:"%",divisor:100,invalid:65535},1029,0,33,{min:30,max:1800,change:100}),
    battery(),
  ];
}

function climate(node,value) {
  const exposes=property(node,"exposes");
  check(ts.isArrayLiteralExpression(exposes) && exposes.elements.length===2 &&
    exposes.elements[1].getText()==="e.battery()","unsupported thermostat exposes");
  const calls=new Map();
  let call=exposes.elements[0];
  while (ts.isCallExpression(call) && ts.isPropertyAccessExpression(call.expression)) {
    const method=call.expression.name.text;
    check(!calls.has(method),"duplicate climate method");
    calls.set(method,call.arguments);
    call=call.expression.expression;
  }
  check(call.getText()==="e" && [...calls.keys()].join()===
    "withRunningState,withSystemMode,withLocalTemperatureCalibration,withLocalTemperature,withSetpoint,climate",
    "unknown climate behavior");
  const [key,min,max,step]=calls.get("withSetpoint").map(arg=>value(arg));
  const [lo,hi,increment]=calls.get("withLocalTemperatureCalibration").map(arg=>value(arg));
  const modes=value(calls.get("withSystemMode")[0]);
  check([min,max,step,lo,hi,increment].every(Number.isFinite) && min===4 && max===35 && step===0.5 && lo===-12.7 && hi===12.7 && key==="occupied_heating_setpoint" && modes.join()==="off,auto,heat" &&
    calls.get("withSystemMode")[1].getText()==="ea.ALL" &&
    value(calls.get("withRunningState")[0]).join()==="idle,heat" &&
    calls.get("withRunningState")[1].getText()==="ea.STATE_GET","unsupported thermostat access or modes");
  const degrees={type:"number",unit:"°C",divisor:100};
  const report=(change,min=0)=>({min,max:3600,change});
  return [
    attribute("temperature","Local temperature","Current temperature measured on the device",
      {...degrees,invalid:-32768,min:null,max:null,step:null},513,0,41,report(10,10)),
    attribute("setpoint","Heating setpoint","Temperature setpoint",{...degrees,min,max,step,invalid:-32768},513,18,41,report(10),true),
    attribute("system_mode","System mode","Mode of this device",
      {type:"enum",options:modes.map((value,i)=>({raw:[0,1,4][i],value}))},513,28,48,report(0),true),
    attribute("heating","Running state","The current running state: heating or idle",{type:"bit",bit:0},513,41,25,report(0)),
    battery(),
    attribute("temperature_calibration","Local temperature calibration","Offset to add/subtract to the local temperature",
      {...degrees,divisor:10,min:lo,max:hi,step:increment},513,16,40,null,true,"config"),
  ];
}

function customField(method,options,cluster,constants,value) {
  const args={};
  for (const field of options.properties) {
    check(ts.isPropertyAssignment(field),"dynamic ZCL options");
    const name=field.name.text;
    check(["name","label","homeassistant","cluster","attribute","entityCategory","description","valueMin","valueMax",
      "valueStep","unit","scale","precision","lookup","valueOn","valueOff","access","fzConvert"].includes(name)
      && !Object.hasOwn(args,name),"unsupported ZCL option: "+name);
    args[name]=name==="description" ? text(field.initializer,value)
      : name==="fzConvert" ? field.initializer : value(field.initializer);
  }
  const {name,description,access="ALL",entityCategory="config",fzConvert}=args;
  const attr=cluster.attributes[args.attribute];
  const writable=access==="ALL";
  check(cluster.name===args.cluster && attr?.name===args.attribute && (writable ? attr.write===true : access==="STATE_GET")
    && ["config","diagnostic"].includes(entityCategory) && attr.manufacturerCode===undefined,"invalid ZCL attribute or access");
  const words=name.replaceAll("_"," ");
  const label=args.label?.trim() || (name==="timer_mode_target_temp" ? "Timer mode target temperature"
    : words[0].toUpperCase()+words.slice(1));
  let kind;
  if (method==="numeric") {
    kind={type:"number",unit:args.unit==="minutes" ? "min" : args.unit??"",
      ...(args.scale!==undefined && {divisor:args.scale}),min:args.valueMin??null,max:args.valueMax??null,step:args.valueStep??null};
    check(args.precision===undefined || 10**(-args.precision)===kind.step,"unsupported precision");
    if (fzConvert) {
      check(name==="timer_mode_target_temp" && args.attribute==="temporaryModeTemp" && args.scale===100 &&
        fzConvert.getText()==="trvzbTimerModeTempFzConvert","unknown numeric conversion");
      reviewed(constants.get(fzConvert.getText())?.node,"77728448cd24db879098465b","timer sentinel");
      kind.invalid=0;
    }
  } else if (method==="enumLookup") {
    kind={type:"enum",options:Object.entries(args.lookup).map(([value,raw])=>({value,raw}))};
    if (fzConvert) {
      check(name==="temperature_sensor_select" && args.attribute==="temperatureSensorSelect" &&
        args.lookup.remote_temperature===1,"unknown sensor mapping");
      reviewed(fzConvert,"c593819e408f44e53bf5ef2b","sensor reports");
      reviewed(constants.get("getSonoffTemperatureSensorSelect")?.node,"1efb3d86ff17238c6dcd012a","sensor source");
      kind.options.push({raw:3,value:"remote_temperature"});
    }
  } else {
    check(method==="binary" && !fzConvert,"unknown binary conversion");
    kind={type:"binary",on:args.valueOn[1],off:args.valueOff[1]};
  }
  return attribute(name,label,description,kind,cluster.ID,attr.ID,attr.type,null,writable,entityCategory);
}

function schedule(constants,value) {
  const fn=property(constants.get("sonoffExtend")?.node,"weeklySchedule");
  reviewed(fn,"9e3592116dced91d54e6520f","weekly schedule");
  const description=text(fn.body.statements[0].declarationList.declarations[0].initializer,value)
    .replace("04:00/20","00:00/20").replace("at 04:00","at 00:00");
  return {key:"weekly_schedule",label:"Weekly schedule",place:"config",writable:true,
    description:description+" The valve does not report its schedule, so the days show what was saved here.",
    kind:{type:"weekly_schedule",min:4,max:35,step:0.5,max_transitions:6}};
}

function sonoff(node,extensions,aliases,constants,value) {
  const valve=Boolean(property(node,"exposes"));
  check(valve===extensions.some(c=>c.arguments?.[0]?.text==="customSonoffTrvzb"),"unexpected thermostat structure");
  const features=valve ? climate(node,value) : measurements();
  const expected=valve ? {"m.customLocalTemperatureCalibrationRange":{min:-12.7,max:12.7},
    "m.customTimeResponse":"1970_UTC"} : {"m.temperature":null,"m.humidity":null,"m.battery":null,
    "m.bindCluster":{cluster:"genPollCtrl",clusterType:"input"}};
  const extra=[];
  let cluster, weekly, gate=false;
  for (const call of extensions) {
    const method=call.expression.getText();
    const [arg,config]=call.arguments;
    if (method.startsWith("m.")) check(aliases.get("m")==="*","invalid modernExtend import");
    if (method==="m.deviceAddCustomCluster") {
      check(!cluster && call.arguments.length===2,"duplicate custom cluster");
      cluster=value(config);
      check(cluster.ID===0xfc11 && cluster.name===value(arg) && cluster.manufacturerCode===undefined &&
        !Object.keys(cluster.commands).length && !Object.keys(cluster.commandsResponse).length,"unsupported SONOFF cluster");
    } else if (Object.hasOwn(expected,method)) {
      const option=value(arg)??null;
      check(call.arguments.length<=1 && (JSON.stringify(option)===JSON.stringify(expected[method]) ||
        method==="m.battery" && JSON.stringify(option)==='{"percentage":true}'),"unsupported "+method+" options");
      delete expected[method];
    } else if (method==="sonoffExtend.weeklySchedule" && valve && !weekly && !arg) {
      weekly=schedule(constants,value);
    } else if (method==="withConditionalExpose" && valve && !gate) {
      reviewed(call,"bfaacf39c797962a3e8943d8","firmware-dependent screen orientation");
      check(arg.expression.getText()==="m.enumLookup" && cluster.ID===0xfc11,"unexpected screen orientation");
      extra.push(customField("enumLookup",arg.arguments[0],cluster,constants,value));
      gate=true;
    } else {
      check(cluster && ["m.numeric","m.enumLookup","m.binary"].includes(method) &&
        call.arguments.length===1 && ts.isObjectLiteralExpression(arg),"unsupported SONOFF extension "+method);
      extra.push(customField(method.slice(2),arg,cluster,constants,value));
    }
  }
  check(cluster && Object.keys(expected).length===0 && (!valve || weekly && gate),"incomplete SONOFF extensions");
  if (valve) {
    const order=["child_lock","open_window","frost_protection_temperature","valve_opening_degree","valve_closing_degree",
      "temperature_accuracy","smart_temperature_control","temperature_sensor_select","external_temperature_input",
      "temporary_mode_select","temporary_mode_duration","timer_mode_target_temp","weekly_schedule"];
    const rank=field=>field.place==="diagnostic" ? Infinity : order.includes(field.key) ? order.indexOf(field.key) : order.length;
    extra.push(weekly);
    extra.sort((a,b)=>rank(a)-rank(b));
  }
  return {card:valve?"thermostat":"sensor",binds:[32],features:[...features,...extra],
    ...(valve && {time_base:"unix1970",name:"Radiator valve"})};
}

// Route the legacy Hue brightness and startup semantics through the same
// native extensions, using the physical limits from the actual light wrapper.
export function vendorZcl(node,row,aliases,constants) {
  if (!["Philips","SONOFF"].includes(row.vendor)) return;
  const value=staticResolver(constants).value;
  const list=property(node,"extend");
  if (!list || !ts.isArrayLiteralExpression(list)) return;
  const calls=list.elements;
  const wall=row.vendor==="Philips" && property(node,"toZigbee")?.getText().includes("philips.tz.hue_wall_switch_device_mode");
  const sensor=row.vendor==="SONOFF" && calls.some(c=>ts.isCallExpression(c) &&
    c.expression.getText()==="m.deviceAddCustomCluster" && ["customSonoffSnzb02d","customSonoffSnzb02p","customSonoffTrvzb"].includes(c.arguments[0]?.text));
  const white=row.vendor==="Philips" && ["LWA017","LTA009","LTA005"].includes(row.model);
  if (!wall && !sensor && !white) return;
  check(!row.manufacturer && !property(node,"fingerprint") && !property(node,"whiteLabel"),"unsupported variant");
  const identity={model:row.model,vendor:row.vendor,description:value(property(node,"description")),tuya_time_since_2000:false};
  if (!wall && !sensor) {

    const profile=standardProfile(node,aliases,constants);
    const [light,effects,identify]=profile.extends;
    const ct=light.color_temp;
    check(profile.extends.length===3 && light.type==="light" && light.brightness && !light.color && light.power_on_behavior &&
      light.minimum_brightness===2 && profile.ota && effects.type==="philips_effects" && !effects.gradient &&
      identify.type==="identify" && (!ct || ct.max===454 && ct.startup && [153,222].includes(ct.min)),
      "unsupported change in Hue white capabilities");
    return {...identity,card:"light",extends:[{type:"hue_white",...(ct && {color_temp_min:ct.min})}]};
  }
  const hooks=wall ? {extend:"4536fe0c82649fd83b108691",fromZigbee:"a577ffab241ffb68089a87f8",
    exposes:"626f3b39bbc64a8ded6f44b8",toZigbee:"2b5cd3e8397de95ffeef7e30",configure:"b36efc1b13562a918c853f67"}
    : property(node,"exposes") ? {fromZigbee:"7e7e5f3d7d8aaa69d67d867e",toZigbee:"129ba581ad874ab820a523ff",
      configure:"f3df5b24907acbcc619affc5"} : {};
  for (const [name,hash] of Object.entries(hooks)) reviewed(property(node,name),hash,name);
  const allowed=new Set(["zigbeeModel","model","description","vendor","ota","extend",...Object.keys(hooks)]);
  if (hooks.configure) allowed.add("exposes");
  check(node.properties.every(p=>ts.isPropertyAssignment(p) && allowed.delete(p.name.text)) &&
    value(property(node,"ota"))===true && !row.manufacturer,"unsupported device policy");
  if (wall) {
    check(aliases.get("philips")==="philips:namespace","unrecognized Hue namespace");
    return {...identity,card:"sensor",binds:[6,0xfc00],extends:[{type:"hue_wall_switch"}]};
  }
  return {...identity,...sonoff(node,calls,aliases,constants,value)};
}
