import { philipsColorStateComplete, philipsColorValidSetComplete, temperatureComplete } from "./color-contract.mjs";
import {isDeepStrictEqual} from "node:util";
import { fingerprint } from "./reference-context.mjs";
import { expandedTuyaWriteLimit, legacyBatteryAlarmValues, tuyaRawIntegerWrites, tuyaSteppedWrites, tuyaReportTypes, tuyaWireValues } from "./parity-cases.mjs";
import { sleepySetupContract, commissioningEvidence, hueAvailabilityVerified, tuyaSnapshotEndpoint } from "./parity-setup.mjs";

const directionBits = [["state",1],["get",4],["set",2]];
const number = value => value == null ? "n/a" : value.toFixed(2) + "%";
const percent = (n,d) => d ? Math.round(10000*n/d)/100 : null;
export const groupByFingerprint = rows => {
  const grouped = new Map();
  for (const row of rows) {
    const key = fingerprint(row);
    if (!grouped.has(key)) grouped.set(key,[]);
    grouped.get(key).push(row);
  }
  return grouped;
};

export function ikeaLifecycleResult(outbound) {
  const cases=outbound.filter(test=>test.domain==="ikea_lifecycle");
  if (!cases.length) return undefined;
  const validated=cases.every(test=>test.status==="matched");
  return {verified:validated && cases.some(test=>test.ikea_restore.variant==="defaults") &&
    cases.some(test=>test.ikea_restore.variant==="configured" && test.actual?.frames?.length),
    scenarios:cases.map(({name,status,expected,actual})=>({name,status,expected,actual}))};
}

export function brightnessContractComplete(cases) {
  const checks = new Map(cases.filter(test=>test.domain === "brightness_contract")
    .map(test=>[test.brightness_case,test.status]));
  const rejected = ["negative-level","level-overflow","non-numeric","negative-transition","transition-overflow"];
  if (checks.size === 0 || rejected.some(key=>checks.get(key) !== "matched_rejection")) return false;
  const variants = ["declared-min","preserve-zero","preserve","force-on-zero","force-off",
    "force-off-fade","toggle","zero-transition","fractional","max-transition","percent"];
  const required = ["option","restore","fixed-on-level"];
  for (const state of ["on","off"]) {
    for (let value=0; value<256; value++) required.push(`${state}/${value}`);
    for (const variant of variants) required.push(`${state}/${variant}`);
  }
  return required.every(name=>checks.get(name) === "matched");
}

// The reference has no strict result for these inputs. Require independent
// wire evidence before letting them stop blocking a complete STATE contract.
function provenTemperatureNegative(test) {
  if (test.cluster !== 0x0300 || test.feature !== "color_temp" ||
      test.diagnosis?.category !== "reference_color_sync_error") return false;
  if (test.temperature_domain === "invalid_zcl" && [0, 0xffff].includes(test.input))
    return test.functional_validation === "reserved_temperature_not_published";
  return test.temperature_domain === "unphysical_mired" && test.input === 1 &&
    test.functional_validation === "raw_temperature_preserved_without_inventing_color";
}

// Standard and Philips2 reports can both publish the same property. Require
// an independent complete matrix for each producer before crediting STATE.
function completePhilipsState(key,cases,converterIndices,converters) {
  const kind=key==="state" ? "boolean" : key==="brightness" ? "uint8_complete" : null;
  const contracts=[["philips2_wire",key==="state" ? 2 : 256,"manuSpecificPhilips2"]];
  if (kind) contracts.push([kind,key==="state" ? 2 : 256,key==="state" ? "genOnOff" : "genLevelCtrl"]);
  const covered=new Set();
  for (const [domain,size,cluster] of contracts) {
    const subset=cases.filter(test=>test.domain===domain && (domain==="boolean" || test.feature===key));
    if (!subset.length || subset.some(test=>test.status!=="matched")) return false;
    const producers=new Set(subset.flatMap(test=>test.property_producers?.[key]??[]));
    if (producers.size!==1) return false;
    const [producer]=producers;
    if (converters?.from[producer]?.cluster!==cluster) return false;
    covered.add(producer);
    for (const type of ["attributeReport","readResponse"]) {
      const seen=new Set(subset.filter(test=>test.message_type===type).map(test=>test.input));
      for (let value=0;value<size;value++) if (!seen.has(value)) return false;
    }
  }
  return covered.size===converterIndices.length && converterIndices.every(index=>covered.has(index));
}

function completePhilipsSpeed(cases) {
  const byValue=new Map(cases.filter(test=>test.domain==="philips2_speed_write").map(test=>[test.message.effect_speed,test]));
  for (const [value,wire] of [
    ...Array.from({length:256},(_,raw)=>[raw/255,raw]),[-1,0],[2,255],["bad",0],
  ]) {
    const test=byValue.get(value);
    const frame=test?.actual?.frames?.[0];
    if (test?.status!=="matched" || test.actual.frames.length!==1 || frame.endpoint!==test.endpoint ||
        frame.cluster!==0xfc03 || frame.manufacturer!==0x100b || frame.command!==0 ||
        frame.payload.join(",")!==`128,0,${wire}`) return false;
  }
  return true;
}

// Effect color accepts several continuous encodings. A branch contract
// verifies the boundaries of each encoding with no effect and every exposed
// active effect, including the fallback for an unknown cached effect.
function completePhilipsEffectColor(cases, effectExpose) {
  const values = ["#ff4400","#000000","#ffffff","#ff0000","#00ff00","#0000ff",
    {r:36,g:94,b:201},{x:0,y:0},{x:1,y:1},{x:0.61,y:0.3},
    {hue:0,saturation:100},{hue:30,saturation:80},{hue:359,saturation:50}];
  const modes=new Set([undefined,"none","unknown_0xfe",...(effectExpose?.values??[])]);
  const byInput=new Map(cases.filter(test=>test.domain==="philips2_color_write")
    .map(test=>[JSON.stringify([test.initial_effect,test.message.effect_color]),test]));
  if (!effectExpose?.values?.length) return false;
  for (const mode of modes) {
    for (const value of values) {
      const test=byInput.get(JSON.stringify([mode,value]));
      const frame=test?.actual?.frames?.[0];
      if (test?.status!=="matched" || test.actual.frames.length!==1 || frame.endpoint!==test.endpoint ||
          frame.cluster!==0xfc03 || frame.manufacturer!==0x100b || frame.command!==0 ||
          ![8,40].includes(frame.payload[0]) || frame.payload[1]!==0 ||
          frame.payload.length!==(frame.payload[0]===8 ? 6 : 7)) return false;
      if ([undefined,"none","unknown_0xfe"].includes(mode) && frame.payload[0]!==8) return false;
    }
    if (byInput.get(JSON.stringify([mode,"not-a-color"]))?.status!=="matched_rejection") return false;
  }
  return true;
}

function provenInvalidColorSet(test, kind) {
  // ZCL §2.6.2.5 and Color Control command layouts (§5.2.2.3.9,
  // §5.2.2.3.10 and §5.2.2.3.17) reserve uint16 0xffff as invalid
  // unless the command defines a special meaning for that field.
  if (test.domain !== "color_contract" || test.read_key || test.mock_error ||
      test.actual?.rejected !== true || test.actual.frames?.length !== 0 ||
      test.expected?.rejected || test.expected?.frames?.length !== 1) return undefined;
  const [frame] = test.expected.frames;
  if (frame.endpoint !== test.endpoint || frame.cluster !== 0x0300 ||
      frame.manufacturer !== null || frame.frame_type !== 1) return undefined;

  const xy = kind === "color/color_xy";
  const viaColor = kind === "color_temp" && test.ikea_via_color===true && Number.isFinite(test.message?.color_temp);
  if (xy && frame.command === 7 && frame.payload?.length === 8 &&
      typeof test.message?.color === "string" && /^#[a-z0-9]+$/i.test(test.message.color) &&
      /[^a-f0-9]/i.test(test.message.color.slice(1)) &&
      Object.keys(test.message).every(key=>key==="color" || key==="transition")) {
    // A hash-prefixed RGB token containing a non-hex digit is invalid even
    // under the broader CSS hex grammar.
    return {rule:"invalid_rgb_hex_digit",input:test.message.color,reference_frame:frame};
  }
  const hs = kind === "color/color_hs";
  const offset = (xy || viaColor) && frame.command===7 ? 4 :
    hs && frame.command===6 ? 2 : hs && frame.command===0x43 ? 3 : undefined;
  if (offset!==undefined && typeof test.message?.transition==="number" &&
      test.message.transition*10===0xffff && frame.payload?.length===offset+4 &&
      frame.payload[offset]===0xff && frame.payload[offset+1]===0xff &&
      Object.keys(test.message).every(key=>key===(viaColor ? "color_temp" : "color") || key==="transition"))
    return {rule:"invalid_zcl_color_transition_uint16",input:test.message.transition,reference_frame:frame};
}

const gradientStyles = ["linear","scattered","mirrored"];

function gradientCoverage(key,direction,cases) {
  if (direction==="state" && ["gradient","gradient_style"].includes(key)) {
    const byReport=new Map(cases.filter(test=>test.domain==="philips_gradient_state")
      .map(test=>[JSON.stringify([test.message_type,test.input]),test]));
    return ["attributeReport","readResponse"].every(type=>gradientStyles.every(style=>
      Array.from({length:9},(_,i)=>i+1).every(count=>{
        const test=byReport.get(JSON.stringify([type,`${style}/${count}`]));
        return test?.status==="matched" && test.actual.gradient?.length===count &&
          test.actual.gradient_xy?.length===count && test.actual.gradient_style===style;
      })));
  }
  if (direction!=="set") return false;
  const byLabel=new Map(cases.filter(test=>test.domain==="philips_gradient_set").map(test=>[test.gradient_case,test]));
  const matched=label=>byLabel.get(label)?.status==="matched";
  const tested=label=>byLabel.has(label);
  if (key==="gradient")
    return matched("default-style") && gradientStyles.every(style=>
      Array.from({length:9},(_,i)=>i+1).every(count=>matched(`${style}/${count}`))) &&
      byLabel.get("too-many")?.status==="matched_rejection" && tested("empty") && tested("invalid-hex");
  if (key==="gradient_style")
    return tested("invalid-style") && gradientStyles.every(style=>matched(`combined/${style}`) &&
      byLabel.get(`cached/${style}`)?.extension?.category==="cached_gradient_style");
  if (key==="gradient_scale" || key==="gradient_offset")
    return matched("combined") && matched("native-light") &&
      (matched("native-effect") || byLabel.get("native-effect")?.functional_equivalence?.category==="philips2_disjoint_effect_and_gradient_params") &&
      Array.from({length:249},(_,raw)=>raw).every(raw=>matched(`wire/${raw}`));
  return false;
}

function gradientNegative(test,key,feature) {
  if (test.domain!=="philips_gradient_set" || test.mock_error || test.actual?.frames?.length!==0 ||
      !test.expected || test.expected.rejected || Object.keys(test.message).length!==1) return;
  const value=test.message[key];
  if (key==="gradient" && Array.isArray(value)) {
    if (test.gradient_case==="empty" && !value.length && test.expected.frames?.length===0 &&
        test.converter_indices?.length===1 && test.status==="unverified")
      return "empty_gradient_sends_no_frames";
    const frame=test.expected.frames?.[0];
    if (test.gradient_case==="invalid-hex" && value.length===1 && /^#[a-z0-9]+$/i.test(value[0]) &&
        /[^a-f0-9]/i.test(value[0].slice(1)) && test.actual.rejected===true && test.expected.frames?.length===1 &&
        frame.cluster===0xfc03 && frame.manufacturer===0x100b && frame.command===0 && frame.endpoint===test.endpoint)
      return "invalid_gradient_rgb";
  }
  if (key==="gradient_style" && test.gradient_case==="invalid-style" && feature.values?.length &&
      typeof value==="string" && !feature.values.includes(value.toLowerCase()) &&
      test.actual.rejected===true && test.expected.frames?.length===0)
    return "invalid_gradient_style";
}

function ikeaConfigComplete(row,feature,direction,cases) {
  const key=feature.mqtt_property;
  if (row.vendor!=="IKEA" || feature.endpoint!=null || !["level_config","color_options"].includes(key) || direction==="get")
    return false;
  const fields=row.exposes.matching.map(item=>item.feature).filter(child=>
    child.endpoint==null && child.path.length===2 && child.path[0]===key &&
    (direction==="state" || child.access&2));
  return fields.length>0 && fields.every(child=>{
    const field=child.path[1];
    if (!["execute_if_off","current_level_startup","on_level"].includes(field)) return false;
    const tests=cases.filter(test=>test.domain==="ikea_config_wire" && test.config_child===field && test.status==="matched");
    if (direction==="state") {
      return ["attributeReport","readResponse"].every(type=>{
        const observed=new Map(tests.filter(test=>test.message_type===type).map(test=>[test.input,test.actual?.[key]?.[field]]));
        return Array.from({length:256},(_,raw)=>raw).every(raw=>observed.get(raw)===(
          field==="execute_if_off" ? Boolean(raw&1) : raw===255 ? "previous" :
            raw===0 && field==="current_level_startup" ? "minimum" : raw));
      });
    }
    const wire=Object.fromEntries(tests.map(test=>[test.message[key][field],test.actual?.frames]));
    const values=child.type==="binary" ? [child.value_on,child.value_off] :
      Number.isInteger(child.value_min) && child.value_min>=0 && child.value_max===254 && child.value_min<=child.value_max ?
        [...Array.from({length:255-child.value_min},(_,i)=>i+child.value_min),...(child.presets??[]).map(p=>p.value)] : [];
    return values.length>0 && values.every(value=>wire[value]?.length===1 &&
      wire[value][0].frame_type===0 && wire[value][0].command===2 &&
      wire[value][0].cluster===(key==="color_options" ? 0x0300 : 8));
  });
}

function innrMeterComplete(row,feature,cases) {
  const key=feature.mqtt_property;
  const types={power:0x29,voltage:0x21,current:0x21,energy:0x25};
  if (row.vendor!=="Innr" || feature.endpoint!=null || !Object.hasOwn(types,key)) return false;
  const type=types[key];
  const expectedProducer=type===0x25 ? "seMetering" : "haElectricalMeasurement";
  const expectedCluster=type===0x25 ? 0x0702 : 0x0b04;
  const rows=cases.filter(test=>test.domain==="meter_contract" && test.meter_data_type===type &&
    test.cluster===expectedCluster && test.feature===key);
  const fixed=rows.some(test=>test.meter_variant==="fixed");
  const inputs=type===0x29 ? [-32767,-257,-1,0,1,257,32767] :
    [0,1,257,(type===0x25 ? 2**48 : 2**16)-2];
  const known=new Map(rows.map(test=>[JSON.stringify([test.message_type,test.meter_variant,test.input]),test]));
  if (!fixed && !["attributeReport","readResponse"].every(messageType=>["unknown","zero"].every(variant=>
    meterCalibrationNegative(known.get(JSON.stringify([messageType,variant,257])),key)))) return false;
  return ["attributeReport","readResponse"].every(messageType=>
    (fixed ? ["fixed"] : ["one","fractional"]).every(variant=>inputs.every(input=>{
      const test=known.get(JSON.stringify([messageType,variant,input]));
      const producer=test?.property_producers?.[key];
      return test?.status==="matched" && Number.isFinite(test.actual?.[key]) && producer?.length===1 &&
        (fixed || test.actual[key]===input*(variant==="one" ? 1 : 3/8)) &&
        row.converters?.from[producer[0]]?.cluster===expectedProducer;
    })));
}

function meterCalibrationNegative(test,key) {
  if (test?.domain!=="meter_contract" || test.feature!==key || test.status!=="different" ||
      !Number.isFinite(test.input) || test.expected?.[key]!==test.input ||
      Object.keys(test.expected).length!==1 || !test.actual || Object.keys(test.actual).length!==0) return;
  // A raw sample has no known unit scale without a supplied, non-zero divisor.
  // The positive contract separately checks both 1:1 and non-integral scaling.
  const multiplier={power:0x0604,voltage:0x0600,current:0x0602,energy:0x0301}[key];
  const factors=test.meter_override;
  if (multiplier===undefined || factors?.[multiplier]!==3) return;
  if (test.meter_variant==="unknown" && Object.keys(factors).length===1)
    return "withheld_measurement_without_divisor";
  if (test.meter_variant==="zero" && Object.keys(factors).length===2 && factors[multiplier+1]===0)
    return "withheld_measurement_with_zero_divisor";
}

function zclBatteryProof(cases, converters, legacyIasBattery) {
  const wire=cases.filter(test=>{
    if (test.domain!=="zcl_battery_percent" || test.cluster!==1 ||
        !Number.isInteger(test.input) || test.input<0 || test.input>255) return false;
    const prefix=test.message_type==="readResponse" ? [0x18,0,1,0x21,0,0,0x20] : [0x18,0,10,0x21,0,0x20];
    return test.data?.length===prefix.length+1 && test.data.at(-1)===test.input &&
      prefix.every((byte,index)=>index===1 || test.data[index]===byte);
  });
  const reserved=[];
  for (const type of ["attributeReport","readResponse"]) {
    const tests=new Map(wire.filter(test=>test.message_type===type).map(test=>[test.input,test]));
    for (let raw=0;raw<=255;raw++) {
      const test=tests.get(raw);
      if (!test) return;
      if (raw<=200 || legacyIasBattery && raw<255) {
        const producer=test.property_producers?.battery;
        if (test.status!=="matched" || test.actual?.battery!==raw/2 ||
            producer?.length!==1 || converters?.from[producer[0]]?.cluster!=="genPowerCfg") return;
      } else if (raw===255) {
        if (test.status!=="matched" || !test.actual || Object.hasOwn(test.actual,"battery")) return;
      } else {
        if (test.status!=="different" || !test.actual || Object.keys(test.actual).length!==0 ||
            Object.keys(test.expected ?? {}).length!==1 || test.expected.battery!==raw/2) return;
        reserved.push(test);
      }
    }
  }
  return reserved;
}

export function tuyaStateProof(feature,cases,converters,numericContracts,legacySensor) {
  const wire=cases.filter(test=>test.domain==="tuya_dp_wire" && test.cluster===0xef00);
  if (!wire.length) return;
  const [first]=wire;
  const type=first.data[6];
  const numericBinary=type===2 && feature.type==="binary";
  const contract=numericBinary && numericContracts?.find(item=>
    item.key===feature.mqtt_property && item.dp===first.data[5] && item.endpoint===first.endpoint);
  if (numericBinary && (!contract || feature.value_on!==true || feature.value_off!==false ||
      wire.some(test=>test.endpoint!==contract.endpoint))) return;
  const signed8=type===2 && feature.type==="numeric" && feature.value_min===-128 &&
    feature.value_max===127 && feature.value_step===1 && wire.every(test=>test.tuya_signed8===true);
  const values=tuyaWireValues(type,feature.type,legacySensor,signed8);
  if (!values.length || wire.some(test=>test.data[5]!==first.data[5] || test.data[6]!==type ||
      test.data[2]!==tuyaReportTypes.get(test.message_type))) return;
  const key=feature.mqtt_property;
  // Smart Air Housekeeper DP2: the upstream legacy handler discards >1000
  // but its signed JS accumulator passes negative concentrations through.
  // Check the actual four wire bytes, producer and complete output on both paths.
  const pm25=legacySensor && key==="pm25" && type===2 && first.data[5]===2 &&
    feature.type==="numeric" && feature.value_min===0 && feature.value_max===999 &&
    feature.value_step===1 && feature.unit==="µg/m³" && feature.access===1;
  const validPmFrame=t=>Number.isInteger(t.input) && t.input>=-2147483648 && t.input<=2147483647 &&
    t.endpoint===1 && t.cluster===0xef00 && t.feature===key && t.data?.length===13 &&
    t.data[0]===0x19 && t.data[2]===tuyaReportTypes.get(t.message_type) &&
    isDeepStrictEqual(t.data.slice(3),[0,1,2,2,0,4,t.input>>>24,t.input>>>16&255,t.input>>>8&255,t.input&255]);
  const pmRejected=t=>pm25 && t.diagnosis?.category==="reference_publishes_negative_pm25" && t.input<0 && ["sample","tuya_dp_wire"].includes(t.domain) &&
    ["commandDataResponse","commandDataReport"].includes(t.message_type) && validPmFrame(t) &&
    t.status==="different" && isDeepStrictEqual(t.converter_indices,[0]) &&
    isDeepStrictEqual(t.property_producers,{pm25:[0]}) && isDeepStrictEqual(t.expected,{pm25:t.input}) &&
    isDeepStrictEqual(t.actual,{});
  if (pm25) {
    if (converters?.from.length!==1 || converters.from[0].cluster!=="manuSpecificTuya" ||
        !isDeepStrictEqual(converters.from[0].types.toSorted(),["commandDataReport","commandDataResponse"]) ||
        wire.some(t=>!validPmFrame(t))) return;
    const existing=new Set(values);
    for (let raw=0;raw<=1000;raw++) if (!existing.has(raw)) values.push(raw);
  }
  const strictBinary=type===4 && feature.type==="binary" && first.tuya_strict_binary;
  if (strictBinary && (strictBinary.length!==2 || new Set(strictBinary).size!==2 ||
      !strictBinary.every(value=>Number.isInteger(value) && value>=0 && value<=255) ||
      wire.some(test=>!isDeepStrictEqual(test.tuya_strict_binary,strictBinary)))) return;
  const isReservedBinary=test=>{
    if (!strictBinary || strictBinary.includes(test.input)) return false;
    const rejection=/^Value '([0-9]+)' is not allowed, expected one of ([0-9]+),([0-9]+)$/.exec(test.reason ?? "");
    return rejection && Number(rejection[1])===test.input &&
      rejection.slice(2).map(Number).every(value=>strictBinary.includes(value)) && rejection[2]!==rejection[3];
  };
  const invalidSigned8=test=>signed8 && (test.input < -128 || test.input > 255) &&
    test.status==="different" && test.diagnosis?.category==="reference_publishes_invalid_tuya_signed8" &&
    Object.keys(test.actual ?? {}).length===0 &&
    test.expected?.[key]===(test.input>=128 ? test.input-256 : test.input);
  const isRejected=test=>pmRejected(test) || invalidSigned8(test) || (feature.type==="enum" || isReservedBinary(test)) && test.status==="unverified" &&
    test.diagnosis?.category==="reference_rejects_raw_enum" && test.actual &&
    Object.keys(test.actual).length===0;
  const proof=new Map(wire.map(test=>[JSON.stringify([test.message_type,test.input]),test]));
  const ignored=new Map(cases.filter(test=>test.domain==="legacy_tuya_ignored_report")
    .map(test=>[JSON.stringify([test.message_type,test.input]),test]));
  for (const messageType of tuyaReportTypes.keys()) {
    if (legacySensor && !["commandDataResponse","commandDataReport"].includes(messageType)) {
      for (const value of values) {
        const test=ignored.get(JSON.stringify([messageType,value]));
        if (test?.status!=="matched" || pm25 && (!validPmFrame(test) || !isDeepStrictEqual(test.expected,{}) || !isDeepStrictEqual(test.actual,{}) || !isDeepStrictEqual(test.converter_indices,[])) || test.data[5]!==first.data[5] || test.data[6]!==type ||
            test.data[2]!==tuyaReportTypes.get(messageType) || Object.keys(test.actual ?? {}).length) return;
      }
      continue;
    }
    const outputs=new Set();
    for (const value of values) {
      const test=proof.get(JSON.stringify([messageType,value]));
      if (!test) return;
      if (isRejected(test)) continue;
      const producer=test.property_producers?.[key];
      if (pm25) {
        const expected=value>1000 ? {} : {pm25:value};
        if (value<0 || test.status!=="matched" || !isDeepStrictEqual(test.converter_indices,[0]) ||
            !isDeepStrictEqual(test.expected,expected) || !isDeepStrictEqual(test.actual,expected)) return;
        if (value>1000) continue;
      }
      // The legacy illuminance converter returns undefined for codes 4..255.
      // Require the actual converter, exact enum byte and both empty results.
      if (legacySensor && key==="brightness_state" && type===4 && first.data[5]===1) {
        const labels=["low","middle","high","strong"];
        const indices=test.converter_indices;
        if (indices?.length!==1 || converters?.from[indices[0]]?.cluster!=="manuSpecificTuya" ||
            !converters.from[indices[0]].types.includes(messageType) || test.status!=="matched" ||
            !isDeepStrictEqual(test.data.slice(5),[1,4,0,1,value])) return;
        if (value>=labels.length) {
          if (producer?.length || !isDeepStrictEqual(test.expected,{}) || !isDeepStrictEqual(test.actual,{})) return;
          continue;
        }
        if (test.actual?.[key]!==labels[value] || test.expected?.[key]!==labels[value]) return;
      }
      // Legacy DP3 always publishes battery_low. Reserved enum bytes omit
      // battery_level from both MQTT messages while retaining the companion bit.
      if (legacySensor && key==="battery_level" && type===4 && value>2 && test.status==="matched" &&
          !producer?.length && !Object.hasOwn(test.actual ?? {},key) && !Object.hasOwn(test.expected ?? {},key) &&
          test.actual?.battery_low===false && test.expected?.battery_low===false) continue;
      if (test.status!=="matched" || !Object.hasOwn(test.actual ?? {},key) ||
          producer?.length!==1 || converters?.from[producer[0]]?.cluster!=="manuSpecificTuya") return;
      if (contract && (producer[0]!==contract.converter || test.actual[key]!==(value===contract.on))) return;
      if (strictBinary && (value!==strictBinary[0] && value!==strictBinary[1] ||
          test.actual[key] !== (value===strictBinary[0] ? feature.value_on : feature.value_off))) return;
      if (signed8 && test.actual[key]!==(value>=128 ? value-256 : value)) return;
      outputs.add(test.actual[key]);
    }
    if (feature.type==="enum" && !feature.values?.every(value=>outputs.has(value))) return;
    if (feature.type==="binary" && ![feature.value_on,feature.value_off].every(value=>outputs.has(value))) return;
    if (feature.type==="numeric" && [...outputs].some(value=>!Number.isFinite(value))) return;
  }
  return pm25 ? cases.filter(pmRejected) : wire.filter(isRejected);
}

function tuyaSteppedSetProof(feature,cases, expansion) {
  const rawInteger=expansion?.wire_domain==="raw_integer" && expansion.data_type===2;
  const multiplier=expansion?.wire_multiplier ?? 1;
  const values=rawInteger ? tuyaRawIntegerWrites(feature,expandedTuyaWriteLimit,multiplier)
    : tuyaSteppedWrites(feature,expansion ? expandedTuyaWriteLimit : undefined);
  const key=feature.mqtt_property;
  const wire=cases.filter(test=>test.domain==="tuya_stepped_write");
  const dp=wire[0]?.tuya_dp;
  if (!values.length || !Number.isInteger(dp) || wire.some(test=>test.tuya_dp!==dp) ||
      expansion && (expansion.generated!==values.length || expansion.dp!==dp ||
        wire.some(test=>test.endpoint!==expansion.endpoint))) return false;
  const tested=new Set(wire.filter(test=>{
    const frame=test.actual?.frames?.[0];
    return test.status==="matched" && test.actual.frames.length===1 && frame.endpoint===test.endpoint &&
      frame.cluster===0xef00 && frame.frame_type===1 && frame.command===0 && frame.manufacturer===null &&
      frame.payload.length===8 && frame.payload.slice(0,4).join(",")===[dp,2,0,4].join(",") &&
      (!rawInteger || Buffer.from(frame.payload.slice(4)).readInt32BE()===Math.round(test.message[key]*multiplier));
  }).map(test=>test.message[key]));
  return values.every(value=>tested.has(value));
}

function legacyIasOccupancyProof(key,cases,converters) {
  const bit={occupancy:0,tamper:2,battery_low:3}[key];
  if (bit===undefined) return false;
  const values=new Set();
  for (const test of cases) {
    if (test.domain!=="legacy_ias_occupancy_notification") continue;
    const producer=test.property_producers?.[key];
    const converter=producer?.length===1 ? converters?.from[producer[0]] : null;
    const raw=test.input;
    if (test.status!=="matched" || test.cluster!==0x0500 || !Number.isInteger(raw) || raw<0 || raw>0xffff ||
        test.message_type!=="commandStatusChangeNotification" ||
        converter?.cluster!=="ssIasZone" || converter.types.length!==1 || converter.types[0]!==test.message_type ||
        test.data?.length!==9 || test.data[0]!==0x19 || test.data[2]!==0 ||
        test.data[3]!== (raw&255) || test.data[4]!== (raw>>8) ||
        test.actual?.[key]!==Boolean(raw & (1<<bit))) return false;
    values.add(raw);
  }
  return values.size===65536;
}

function legacyBatteryAlarmProof(cases,converters) {
  const values=new Set(legacyBatteryAlarmValues());
  const provided={attributeReport:new Set(),readResponse:new Set()};
  for (const test of cases) {
    if (test.domain!=="legacy_ias_battery_alarm") continue;
    const raw=test.input;
    const producer=test.property_producers?.battery_low;
    const converter=producer?.length===1 ? converters?.from[producer[0]] : null;
    const readResponse=test.message_type==="readResponse";
    const prefix=readResponse ? [0x18,0,1,0x3e,0,0,0x1b] : [0x18,0,10,0x3e,0,0x1b];
    if (test.status!=="matched" || test.cluster!==1 || !values.has(raw) ||
        !Object.hasOwn(provided,test.message_type) || converter?.cluster!=="genPowerCfg" ||
        !converter.types.includes(test.message_type) || test.data?.length!==prefix.length+4 ||
        !prefix.every((byte,index)=>index===1 || test.data[index]===byte) ||
        Buffer.from(test.data.slice(prefix.length)).readUInt32LE()!==raw ||
        test.actual?.battery_low!==Boolean(raw & 0x00f03c0f)) return false;
    provided[test.message_type].add(raw);
  }
  return Object.values(provided).every(seen=>seen.size===values.size);
}

// Require one- and two-DP packets, including ignored commands. Every legacy
// relay shares EP1 and only the first DP in an accepted packet has an effect.
export function timerWireProof(feature,direction,cases,proof) {
  const ep=feature.endpoint_id??1, key=feature.mqtt_property;
  if (!proof?.verified || proof.endpoint!==ep || proof.identity!==65536 || proof.encoded!==43201 ||
      proof.rejected!==22335 || feature.path[0]!=="countdown" || feature.type!=="numeric" ||
      feature.value_min!==0 || feature.value_max!==43200 || feature.value_step!==1 || feature.unit!=="s" ||
      key!==(feature.endpoint ? "countdown_l"+ep : "countdown")) return false;
  const seconds=[0,1,60,255,256,43199,43200];
  if (direction==="state") {
    for (const read of [true,false]) for (const attr of [1,2]) for (const value of seconds) {
      const expected={[key]:value};
      if (!cases.some(t=>t.domain==="timer_report" && t.status==="matched" && t.input===value &&
          t.endpoint===ep && t.cluster===6 && t.message_type===(read?"readResponse":"attributeReport") &&
          isDeepStrictEqual(t.data,[24,t.data?.[1],read?1:10,attr,64,...(read?[0]:[]),33,value&255,value>>8]) &&
          isDeepStrictEqual(t.actual,expected) && isDeepStrictEqual(t.expected,expected))) return false;
    }
    return true;
  }
  if (direction!=="set") return false;
  for (const value of seconds) {
    const frames=[{endpoint:ep,cluster:6,manufacturer:null,command:0x42,frame_type:1,
      payload:[0,value&255,value>>8,value&255,value>>8]}];
    if (!cases.some(t=>t.status==="matched" && t.endpoint===ep && isDeepStrictEqual(t.message,{[key]:value}) &&
        isDeepStrictEqual(t.actual?.frames,frames) && isDeepStrictEqual(t.expected?.frames,frames))) return false;
  }
  return [-1,0.5,43201,65535].every(value=>cases.some(t=>t.status==="matched_rejection" &&
    t.endpoint===ep && isDeepStrictEqual(t.message,{[key]:value}) && t.expected?.rejected && t.actual?.rejected &&
    !t.expected.frames?.length && t.actual.frames?.length===0));
}

// TS0726 uses private enum8 encodings, including previous=2 (not 255).
// Keep thrown upstream lookups in the strict totals. Only a complete matrix
// with no local publication for any reserved code can prove safe filtering.
export function sceneStateProof(feature,cases,channels=0) {
  if (channels>1 && ["power_on_behavior","power_outage_memory"].includes(feature.path[0]) &&
      !feature.endpoint && cases.some(t=>t.cluster===6)) {
    if (!Number.isInteger(channels) || channels>12 || cases.length!==channels*512) return;
    for (let ep=1;ep<=channels;ep++) {
      const subset=cases.filter(t=>t.endpoint===ep);
      if (!enumWireProof(feature,subset,ep)) return;
    }
    return {count:cases.length,exceptions:[]};
  }
  return enumWireProof(feature,cases);
}

function enumWireProof(feature,cases,memoryEndpoint) {
  const key=feature.mqtt_property, name=feature.path[0];
  const seen=new Set(), exceptions=[];
  if (name==="action") {
    if (!feature.values?.length || feature.values.length>12 || feature.type!=="enum") return;
    for (const t of cases) {
      const label="scene_"+t.endpoint;
      if (t.domain!=="tuya_scene" || t.cluster!==6 || t.feature!==key ||
          !Number.isInteger(t.endpoint) || t.endpoint<1 || t.endpoint>12 ||
          !Number.isInteger(t.input) || t.input<0 || t.input>255 ||
          !feature.values.includes(label) || t.message_type!=="commandTuyaAction" ||
          !isDeepStrictEqual(t.data,[1,t.data?.[1],0xfd,t.input]) || t.status!=="matched" ||
          !isDeepStrictEqual(t.expected,{action:label}) || !isDeepStrictEqual(t.actual,t.expected)) return;
      seen.add(label+"/"+t.input);
    }
    if (seen.size===256*feature.values.length) return {count:seen.size,exceptions};
    return;
  }
  const spec=new Map([
    ["power_on_behavior",cases[0]?.cluster===6 ? [6,0x8002,["off","on","previous"]] : [0xe001,0xd010,["off","on","previous"]]],
    ["power_outage_memory",[6,0x8002,["off","on","restore"]]],
    ["switch_type",[0xe001,0xd030,["toggle","state","momentary"]]],
    ["switch_mode",[0xe001,0xd020,["switch","scene"]]],
    ["indicator_mode",[6,0x8001,feature.values?.includes("off") ? ["off","off/on","on/off","on"] : ["none","relay","pos"]]],
    ["backlight_mode",[6,0x5000,["OFF","ON"]]],
  ]).get(name);
  if (!spec || cases.length!==512) return;
  const [cluster,attr,values]=spec;
  if (feature.endpoint && (!Number.isInteger(feature.endpoint_id) || feature.endpoint!=="l"+feature.endpoint_id)) return;
  if (name==="backlight_mode" ? feature.type!=="binary" || feature.value_off!=="OFF" || feature.value_on!=="ON" :
      feature.type!=="enum" || !isDeepStrictEqual(feature.values?.slice().sort(),values.slice().sort())) return;
  for (const t of cases) {
    const raw=t.input, read=t.message_type==="readResponse";
    if (t.domain!=="tuya_scene_enum" || t.feature!==key || t.cluster!==cluster ||
        t.endpoint!==(memoryEndpoint??feature.endpoint_id??1) || !Number.isInteger(raw) || raw<0 || raw>255 ||
        (!read && t.message_type!=="attributeReport") ||
        !isDeepStrictEqual(t.data,[24,t.data?.[1],read?1:10,attr&255,attr>>8,...(read?[0]:[]),48,raw])) return;
    if (memoryEndpoint && (cluster!==6 || attr!==0x8002)) return;
    const stateKey=memoryEndpoint ? key+"_l"+memoryEndpoint : key;
    const expected=raw<values.length ? {[stateKey]:values[raw]} : {};
    if (!isDeepStrictEqual(t.actual,expected)) return;
    if (raw<values.length || ["power_on_behavior","power_outage_memory","switch_type"].includes(name)) {
      if (t.status!=="matched" || !isDeepStrictEqual(t.expected,expected)) return;
    } else {
      const reason=name==="switch_mode" ? "Expected one of: 0, 1, got: '"+raw+"'" :
        "Key '"+raw+"' not found in: ["+values.map((_,i)=>i).join(", ")+"]";
      if (t.status!=="unverified" || t.expected!==null || t.reason!==reason) return;
      exceptions.push(t);
    }
    seen.add(t.message_type+"/"+raw);
  }
  if (seen.size===512) return {count:seen.size,exceptions};
}

export function legacyRelayStateProof(feature,cases,channels) {
  const key=feature.mqtt_property;
  const dp=channels===1 ? 1 : Number(feature.endpoint?.slice(1));
  if (!Number.isInteger(dp) || dp<1 || dp>channels || feature.type!=="binary" ||
      key!==(channels===1 ? "state" : "state_l"+dp)) return false;
  for (const [type,command] of tuyaReportTypes) {
    const accepted=[1,2,6].includes(command);
    for (const value of [0,1]) for (const paired of [false,true]) {
      const domain=paired ? "legacy_relay_first_dp" : accepted ? "tuya_dp_wire" : "legacy_tuya_ignored_report";
      const test=cases.find(t=>t.domain===domain && t.input===value && t.message_type===type);
      const payload=[dp,1,0,1,value];
      if (paired) payload.push(dp%channels+1,1,0,1,1-value);
      const expected=accepted ? {[key]:value?"ON":"OFF"} : {};
      if (test?.status!=="matched" || test.endpoint!==1 || test.cluster!==0xef00 ||
          test.data[2]!==command || !isDeepStrictEqual(test.data.slice(5),payload) ||
          !isDeepStrictEqual(test.expected,expected) || !isDeepStrictEqual(test.actual,expected) ||
          !isDeepStrictEqual(test.converter_indices,accepted?[0]:[])) return false;
    }
  }
  return true;
}

// legacy.toZigbee.tuya_switch_state tests value === "ON" and otherwise
// writes OFF. Verify the local toggle against the opposite explicit command.
// Retain both strict mismatches, including the fail-closed unknown state.
export function legacyToggleProof(feature,cases,proof) {
  if (!proof?.on_off_verified || proof.endpoint!==1 || feature.value_toggle!=="TOGGLE") return false;
  const key=feature.mqtt_property, dp=proof.dp;
  if (key!==(proof.channel ? "state_l"+dp : "state") || (!proof.channel && dp!==1)) return false;
  const frame=value=>[{endpoint:1,cluster:0xef00,manufacturer:null,frame_type:1,command:0,payload:[dp,1,0,1,value]}];
  if (cases.length!==5) return false;
  for (const [scenario,state] of [["unknown",undefined],["on",true],["off",false]]) {
    const t=cases.find(c=>c.tuya_toggle_case===scenario);
    if (!t || t.tuya_relay_state!==state || t.tuya_dp!==dp || t.endpoint!==1 ||
        (t.channel??null)!==proof.channel || !isDeepStrictEqual(t.message,{[key]:"TOGGLE"}) ||
        t.status!==(state===true?"matched":"different") || t.expected?.rejected ||
        !isDeepStrictEqual(t.expected?.frames,frame(0))) return false;
    if (state===undefined) {
      if (!t.actual?.rejected || !t.actual.reason?.includes("state is unknown") || t.actual.frames?.length!==0) return false;
    } else if (t.actual?.rejected || !isDeepStrictEqual(t.actual?.frames,frame(Number(!state)))) return false;
  }
  return true;
}

function relaySetEvidence(feature,cases) {
  const {endpoint:channel,mqtt_property:key}=feature;
  if (feature.type!=="binary" || feature.path[0]!=="state" ||
      feature.value_on!=="ON" || feature.value_off!=="OFF") return;
  const writes=cases.filter(test=>test.catalogAudit && test.domain==="finite" && (test.channel ?? null)===channel);
  const [on,off]=["ON","OFF"].map(value=>writes.find(test=>test.message?.[key]===value));
  if (!on || !off || !Number.isInteger(on.tuya_dp) || on.tuya_dp<1 || on.tuya_dp>255 ||
      !Number.isInteger(on.endpoint) || on.endpoint<1 || on.endpoint>240) return;
  const {endpoint,tuya_dp:dp}=on;
  for (const [test,value] of [[on,1],[off,0]]) {
    if (test.status!=="matched" || test.endpoint!==endpoint || test.tuya_dp!==dp ||
        ![test.actual,test.expected].every(result=>{
          const frame=result?.frames?.[0];
          return !result?.rejected && result?.frames?.length===1 && frame.endpoint===endpoint &&
            frame.cluster===0xef00 && frame.command===0 && frame.frame_type===1 &&
            frame.manufacturer===null && frame.payload?.join(",")===[dp,1,0,1,value].join(",");
        })) return;
  }
  const toggleRejected = writes.some(test=>test.message?.[key]==="TOGGLE" &&
    test.status==="matched_rejection" && test.endpoint===endpoint && test.tuya_dp===dp &&
    test.diagnosis?.category==="reference_advertises_but_rejects_toggle" &&
    test.actual?.rejected && test.actual.frames?.length===0 &&
    test.expected?.rejected && !test.expected.frames?.length);
  const unknown = writes.find(test=>test.message?.[key]==="TOGGLE" && test.tuya_toggle_case==="unknown");
  const toggleCases = ["on","off"].map(scenario=>writes.find(test=>test.message?.[key]==="TOGGLE" &&
    test.tuya_toggle_case===scenario && test.endpoint===endpoint && test.tuya_dp===dp &&
    test.status==="intentional_extension" && test.extension?.category==="tuya_relay_toggle"));
  const toggleVerified = Boolean(unknown && toggleRejected && unknown.status==="matched_rejection" &&
    unknown.diagnosis?.category==="reference_advertises_but_rejects_toggle" &&
    unknown.endpoint===endpoint && unknown.tuya_dp===dp && unknown.actual?.rejected &&
    unknown.actual.reason?.includes("state is unknown") && !unknown.actual.frames?.length &&
    toggleCases.every(Boolean));
  return {channel,endpoint,dp,on_off_verified:true,
    toggle_rejected_by_both:toggleRejected && !toggleVerified,toggle_verified:toggleVerified,
    ...(toggleVerified && {toggle_cases:toggleCases.map(test=>test.name)})};
}

// Require both standard command variants, all wire rates and both addressing modes.
export function wallActionsComplete(feature,cases) {
  const tests=cases.filter(t=>t.domain==="hue_wall_action");
  if (tests.length!==2062 || tests.some(t=>t.status!=="matched" || t.endpoint!==1 ||
      t.property_producers?.action?.length!==1 || !isDeepStrictEqual(t.actual,t.expected))) return false;
  const seen=new Set();
  for (const t of tests) {
    const data=t.data;
    if (t.cluster===0xfc00 && data.length===13 && data[0]===0x1d && data[1]===11 && data[2]===16 &&
        data[4]===0 && [1,2].includes(data[5]) && data[9]<=3 && !t.group)
      seen.add("button:"+data[5]+":"+data[9]);
    if (data[0]!==1 || ![undefined,42].includes(t.group)) continue;
    const cmd=data[2];
    if (t.cluster===6 && cmd===2 && data.length===3 || t.cluster===8 && [3,7].includes(cmd) && data.length===3)
      seen.add([cmd,t.group].join(":"));
    if (t.cluster===8 && [1,5].includes(cmd) && data.length===5 && [0,1].includes(data[3]) &&
        Number.isInteger(data[4]) && data[4]>=0 && data[4]<=255 &&
        t.actual.action_rate===(data[4]===255 ? null : data[4]) && t.actual.action_group===t.group)
      seen.add([cmd,t.group,data[3],data[4]].join(":"));
  }
  return seen.size===2062 && isDeepStrictEqual([...new Set(tests.map(t=>t.actual.action))].sort(),[...feature.values].sort());
}

export function sonoffGridComplete(feature,cases) {
  const grid=tuyaSteppedWrites(feature);
  if (!grid.length) return false;
  const writes=cases.filter(t=>t.domain==="sonoff_grid");
  const first=writes[0]?.actual?.frames?.[0];
  if (!first || writes.length!==grid.length || ![513,0xfc11].includes(first.cluster)) return false;
  const seen=new Set();
  for (const test of writes) {
    const frame=test.actual?.frames?.[0];
    if (test.status!=="matched" || !isDeepStrictEqual(test.expected?.frames,test.actual?.frames) ||
        test.actual?.frames?.length!==1 || frame?.command!==2 || frame.frame_type!==0 || frame.endpoint!==1 ||
        frame.manufacturer!==null || frame.cluster!==first.cluster || frame.payload.length<4 ||
        !isDeepStrictEqual(frame.payload.slice(0,3),first.payload.slice(0,3))) return false;
    seen.add(test.message[feature.mqtt_property]);
  }
  return grid.every(value=>seen.has(value)) &&
    new Set(writes.map(t=>t.actual.frames[0].payload.join(","))).size===grid.length;
}

// Compare both directions to a separately constructed ZCL weekly schedule.
// A missing day, count, manufacturer, command or transition fails the contract.
export function valveWeekVerified(key,inbound,outbound) {
  const days=["sunday","monday","tuesday","wednesday","thursday","friday","saturday"];
  const day=days.findIndex(d=>key==="weekly_schedule_"+d);
  if (day<0) return false;
  const select=t=>t.domain==="sonoff_week" && t.audit_property===JSON.stringify([null,key]);
  const reads=inbound.filter(select), writes=outbound.filter(select);
  if (reads.length!==6 || writes.length!==6) return false;
  const points=["00:00/4","00:01/10.5","06:45/22","12:00/18.5","18:30/21.5","23:59/35"];
  return points.every((_,index)=>{
    const n=index+1, message={[key]:points.slice(0,n).join(" ")};
    const bytes=Buffer.alloc(n*4);
    for(let i=0;i<n;i++){
      const [time,temp]=points[i].split("/");
      const [hour,minute]=time.split(":").map(Number);
      bytes.writeUInt16LE(60*hour+minute,i*4);
      bytes.writeInt16LE(100*Number(temp),i*4+2);
    }
    const payload=[n,1<<day,1,...bytes];
    const frames=[{endpoint:1,cluster:513,command:1,manufacturer:null,frame_type:1,payload}];
    return reads.some(t=>t.status==="matched" && t.cluster===513 && t.endpoint===1 &&
      t.data[0]===25 && t.data[2]===0 && isDeepStrictEqual(t.data.slice(3),payload) &&
      isDeepStrictEqual(t.actual,message) && isDeepStrictEqual(t.expected,message)) &&
      writes.some(t=>t.status==="matched" && isDeepStrictEqual(t.message,message) &&
        isDeepStrictEqual(t.expected.frames,frames) && isDeepStrictEqual(t.actual.frames,frames));
  });
}

// Every possible byte via both Report Attributes and Read Attributes Response.
// Reserved values require both an explicit lookup failure and no Zhub state.
export function valveByteContract(key,cases) {
  const specs={
    screen_orientation:[33,32,{0:"flipped",2:"standard"}],
    temporary_mode_select:[0x6014,32,{0:"boost",1:"timer"}],
    smart_temperature_control:[0x6017,24,null],
  };
  if (!Object.hasOwn(specs,key)) return;
  const [attr,type,lookup]=specs[key], seen=new Set(), rejected=[];
  for (const test of cases.filter(t=>t.domain==="uint8_complete")) {
    const raw=test.input, read=test.message_type==="readResponse";
    if (!Number.isInteger(raw) || raw<0 || raw>255 || test.endpoint!==1 || test.cluster!==64529 ||
        test.feature!==key || !["readResponse","attributeReport"].includes(test.message_type) ||
        test.data[0]!==24 || !isDeepStrictEqual(test.data.slice(2),
          [read?1:10,attr&255,attr>>8,...(read?[0]:[]),type,raw])) return;
    const value=lookup ? lookup[raw] : raw===2;
    if (value===undefined) {
      if (test.status!=="unverified" || test.expected!==null ||
          test.diagnosis?.category!=="reference_rejects_raw_enum" || !isDeepStrictEqual(test.actual,{})) return;
      rejected.push(test);
    } else if (test.status!=="matched" || test.property_producers?.[key]?.length!==1 ||
        !isDeepStrictEqual(test.expected,{[key]:value}) || !isDeepStrictEqual(test.actual,test.expected)) return;
    seen.add(raw+(read?256:0));
  }
  if (seen.size===512) return rejected;
}

// A single successful report is insufficient for this packed, optional
// attribute. Require both message types, all channels and both timer states.
export function inchingProof(channels,tests) {
  if (!Number.isInteger(channels) || channels<1 || channels>6) return false;
  const remaining=new Set();
  for (const type of ["attributeReport","readResponse"]) {
    for (let ep=1;ep<=channels;ep++) for (const enabled of [0,1])
      for (const time of [0,1,127,128,255,256,32768,65535])
        remaining.add([type,ep,enabled,time].join("/"));
    if (channels>1) remaining.add(type+"/combined");
  }
  for (const t of tests) {
    const read=t.message_type==="readResponse";
    const bytes=Buffer.from(t.input,"base64");
    if (t.status!=="matched" || t.cluster!==0xe000 || t.endpoint!==1 || !bytes.length ||
        bytes.length%3 || t.converter_indices?.length!==1 ||
        !isDeepStrictEqual(t.data,[24,t.data?.[1],read?1:10,3,208,...(read?[0]:[]),66,t.input.length,...Buffer.from(t.input)])) return false;
    const state={};
    for (let i=0;i<bytes.length;i+=3) {
      const tag=bytes[i],enabled=tag&1,time=bytes.readUInt16BE(i+1);
      const ep=1+[0,2,4,8,16,32].indexOf(tag-enabled);
      if (!ep || ep>channels || Object.hasOwn(state,"inching_time_"+ep)) return false;
      state["inching_control_"+ep]=enabled?"ENABLE":"DISABLE";
      state["inching_time_"+ep]=time;
      if (bytes.length===3 && !remaining.delete([t.message_type,ep,enabled,time].join("/"))) return false;
    }
    if (bytes.length>3 && (bytes.length!==3*channels || !remaining.delete(t.message_type+"/combined"))) return false;
    if (!isDeepStrictEqual(t.expected,{inching_control_set:state}) || !isDeepStrictEqual(t.actual,t.expected)) return false;
  }
  return remaining.size===0;
}

// An isolated codec result alone says nothing about profile dispatch.
export function inactiveInchingProof(row,inbound) {
  const channels=row.tuya_switch_channels;
  const index=row.converters?.from.filter(c=>c.cluster==="manuSpecificTuya4");
  const proof=row.dynamic_exposes_validation, lifecycle=row.lifecycle_validation;
  if (!channels || row.inching_channels || index?.length!==1 ||
      !isDeepStrictEqual(index[0].types,["attributeReport","readResponse"]) ||
      !lifecycle?.verified || lifecycle.scope!=="tuya_switch_registry" ||
      lifecycle.clusters.some(([name,id])=>name==="manuSpecificTuya4" || id===0xe000) ||
      !proof?.manufacturer_branches?.includes(row.manufacturer) ||
      !isDeepStrictEqual(proof.inputs,["manufacturerName","modelID","isDummyDevice"]) ||
      !row.exposes || row.exposes.matching.some(({feature:f})=>f.mqtt_property==="inching_control_set") ||
      row.exposes.additional.some(({feature:f})=>f.mqtt_property==="inching_control_set")) return;
  const isolated=inbound.filter(t=>t.domain==="tuya_inching_codec");
  const live=inbound.filter(t=>t.domain==="tuya_unregistered_inching");
  if (!inchingProof(channels,isolated) || live.length!==isolated.length) return;
  const signature=t=>JSON.stringify([t.endpoint,t.cluster,t.message_type,t.input,t.data[0],...t.data.slice(2)]);
  const expected=new Set(isolated.map(signature));
  if (isolated.some(t=>t.isolated_inching_codec!==channels || t.converter_indices[0]!==index[0].index) ||
      live.some(t=>!t.expectNoConverter || t.isolated_inching_codec || t.status!=="matched" ||
        !isDeepStrictEqual(t.converter_indices,[]) || !isDeepStrictEqual(t.actual,{}) ||
        !isDeepStrictEqual(t.expected,{}) || !expected.delete(signature(t))) || expected.size) return;
  return {converter:index[0].index,ignored_frames:live.length,isolated_codec_cases:isolated.length};
}

// Only the first handler can be selected for this fingerprint. Require
// GET, ON, OFF and full enum8 coverage before classifying a masked alias.
export function shadowedBacklight(row,coverage,outbound) {
  if (row.tuya_switch_channels!==1 || !row.backlight_routes ||
      !row.dynamic_exposes_validation?.manufacturer_branches?.includes(row.manufacturer) ||
      !row.lifecycle_validation?.verified || !row.exposes || row.exposes.different.length ||
      row.exposes.missing.length || row.exposes.additional.length ||
      row.exposes.matching.some(({feature:f})=>f.path[0]==="indicator_mode")) return;
  const key="backlight_mode";
  const writers=row.converters.to.filter(c=>c.keys.includes(key));
  if (writers.length!==2 || writers.some(c=>!c.get || !c.set) ||
      !isDeepStrictEqual(writers[0].keys,[key]) || !isDeepStrictEqual(writers[1].keys,[key,"indicator_mode"])) return;
  const [first,second]=writers.map(w=>w.index);
  if (first>=second || !isDeepStrictEqual(row.backlight_routes,[
    {index:first,calls:[["read","genOnOff",["tuyaBacklightSwitch"]],["write","genOnOff",{tuyaBacklightSwitch:0}],
      ["write","genOnOff",{tuyaBacklightSwitch:1}]],rejected:false},
    {index:second,calls:[["read","genOnOff",["tuyaBacklightMode"]],["write","genOnOff",{tuyaBacklightMode:0}]],rejected:true}
  ])) return;
  const fields=coverage.find(f=>f.property===key)?.directions;
  if (fields?.state?.scene_wire_cases!==512 || ["state","get","set"].some(d=>fields[d]?.status!=="verified")) return;
  for (const value of [null,"OFF","ON"]) {
    const frame={endpoint:1,frame_type:0,cluster:6,command:value===null?0:2,manufacturer:null,
      payload:value===null?[0,80]:[0,80,48,Number(value==="ON")]};
    if (!outbound.some(t=>t.status==="matched" && t.reference_writer==null &&
      (value===null?t.read_key===key:isDeepStrictEqual(t.message,{[key]:value})) &&
      isDeepStrictEqual(t.converter_indices,[first]) && isDeepStrictEqual(t.expected,{frames:[frame]}) &&
      isDeepStrictEqual(t.actual,t.expected))) return;
  }
  return {selected:first,shadowed:second,property:key,attribute:0x5000};
}

export function assessBehavior(row, inbound, outbound) {
  const differences = [], untested = [], coverage = [];
  const provenRejections=new Set();
  const requirements = row.exposes ? [
    ...row.exposes.matching.map(item=>[item.id,item.feature]),
    ...row.exposes.missing.map(item=>[item.id,item.expected]),
    ...row.exposes.different.map(item=>[item.id,item.expected]),
  ].filter(([,feature])=>feature.path.length === 1) : [];
  const expandedTuya = new Map((row.coverage_expansion ?? []).filter(item=>item.generated>0)
    .map(item=>[item.property,item]));
  const rootsByWire = new Map();
  for (const [id,feature] of requirements) {
    const existing = rootsByWire.get(feature.mqtt_property) ?? [];
    rootsByWire.set(feature.mqtt_property,[...existing,id]);
  }
  for (const [id, feature] of requirements) {
    const key = feature.mqtt_property;
    const commonInbound = inbound.filter(test => test.audit_property ? test.audit_property===id :
      (test.observed_properties ?? []).includes(key) ||
      test.feature === key && (["uint8_complete","philips2_wire","philips2_temperature_wire"].includes(test.domain) || test.temperature_domain));
    const entry = {id,property:key,directions:{}};
    for (const [direction,bit] of directionBits) {
      if (!(feature.access & bit)) continue;
      const cases = direction === "state" ? commonInbound : outbound.filter(test =>
        (test.audit_property === id || !test.audit_property && rootsByWire.get(key)?.length === 1 &&
          (test.read_key === key || Object.hasOwn(test.message ?? {},key))) &&
        (direction === "get" ? Boolean(test.read_key) : !test.read_key));
      const failed = cases.filter(test=>test.status === "different");
      const matched = cases.filter(test=>test.status === "matched");
      const unresolved = cases.filter(test=>test.status === "unverified");
      const uniqueWireProperty = rootsByWire.get(key)?.length === 1;
      // Equality on a positive case proves that case only. A Boolean state
      // contract needs both raw values on reports and read responses, with no
      // additional cluster converter/message branches.
      const relevantProducer = test => test.property_producers?.[key] ?? test.converter_indices;
      const finiteProducer = index => row.converters?.from[index]?.types.every(
        type=>["attributeReport","readResponse"].includes(type));
      const observedBy = [...new Set(matched.filter(test => (test.observed_properties ?? []).includes(key))
        .flatMap(test=>relevantProducer(test) ?? []))];
      const booleanComplete = direction === "state" && uniqueWireProperty && feature.type === "binary" &&
        observedBy.length === 1 && finiteProducer(observedBy[0]) &&
        ["attributeReport","readResponse"].every(type=>[0,1].every(input=>matched.some(test=>
          test.domain === "boolean" && test.message_type === type && test.input === input &&
          relevantProducer(test)?.length === 1 && relevantProducer(test)[0] === observedBy[0])));
      const uint8Domain = direction === "state" && ["enum","numeric"].includes(feature.type) && uniqueWireProperty &&
        inbound.filter(test=>test.domain === "uint8_complete" && test.feature === key);
      const startUpOnOff = {0:"off",1:"on",2:"toggle",255:"previous"};
      const uint8Complete = Boolean(uint8Domain?.length) && uint8Domain.every(test=>test.status === "matched" &&
        (feature.path[0] !== "power_on_behavior" || test.actual?.[key] ===
          (feature.values?.includes(startUpOnOff[test.input]) ? startUpOnOff[test.input] : undefined))) &&
        observedBy.length === 1 && finiteProducer(observedBy[0]) &&
        ["attributeReport","readResponse"].every(type=>new Set(uint8Domain.filter(test=>test.message_type===type)
          .map(test=>test.input).filter(input=>Number.isInteger(input)&&input>=0&&input<256)).size === 256);
      const finiteSetComplete = direction === "set" && uniqueWireProperty && ["enum","binary"].includes(feature.type) &&
        (feature.type === "enum" ? feature.values : [feature.value_on,feature.value_off,feature.value_toggle])
          .filter(value=>value !== undefined).every(value=>matched.some(test=>test.domain === "finite" && Object.is(test.message[key],value))) &&
        matched.some(test=>test.domain === "finite");
      const timerVerified=uniqueWireProperty && (row.model==="TS0726" || row.tuya_switch_channels>0) &&
        timerWireProof(feature,direction,cases,row.scene_timers?.[key]);
      const sceneState=direction==="state" && uniqueWireProperty && (row.model==="TS0726" || row.tuya_switch_channels>0) &&
        sceneStateProof(feature,cases,row.tuya_switch_channels);
      if (sceneState) for (const test of sceneState.exceptions) provenRejections.add(test);
      const valveState=direction==="state" && uniqueWireProperty && valveStateContract(row,key,cases);
      if (valveState) for (const t of [...failed,...unresolved]) provenRejections.add(t);
      const valveBytes=direction==="state" && uniqueWireProperty && row.vendor==="SONOFF" &&
        row.model==="TRVZB" && valveByteContract(key,cases);
      if (valveBytes) for (const test of valveBytes) provenRejections.add(test);
      const weekVerified=row.vendor==="SONOFF" && row.model==="TRVZB" && uniqueWireProperty &&
        feature.type==="text" && feature.access===3 && valveWeekVerified(key,inbound,outbound);
      const wallActions = direction==="state" && uniqueWireProperty && key==="action" && row.vendor==="Philips" &&
        feature.type==="enum" && wallActionsComplete(feature,cases);
      const sonoffGrid = direction==="set" && uniqueWireProperty && row.vendor==="SONOFF" &&
        feature.type==="numeric" && sonoffGridComplete(feature,cases);
      const brightnessComplete = direction === "set" && key === "brightness" && uniqueWireProperty &&
        brightnessContractComplete(cases);
      const colorContractVendor=["Philips","IKEA","Innr","Tuya"].includes(row.vendor);
      const philipsColorState=direction==="state" && colorContractVendor &&
        philipsColorStateComplete(feature,cases,row.converters,row.vendor==="Philips");
      const philipsColorValidSet=direction==="set" && colorContractVendor &&
        philipsColorValidSetComplete(feature,cases);
      const philipsColorGet=direction==="get" && row.vendor==="Philips" &&
        ["color/color_xy","color/color_hs"].includes(feature.path[0]) &&
        matched.some(test=>test.domain==="color_contract" && test.read_key==="color" &&
          test.audit_property===id && test.actual?.frames?.length===1 &&
          test.actual.frames[0].endpoint===test.endpoint && test.actual.frames[0].cluster===0xfc03 &&
          test.actual.frames[0].manufacturer===0x100b && test.actual.frames[0].command===0 &&
          test.actual.frames[0].frame_type===0 && test.actual.frames[0].payload.join(",")==="2,0");
      const standardColorGet=direction==="get" && colorContractVendor && row.vendor!=="Philips" &&
        ["color/color_xy","color/color_hs"].includes(feature.path[0]) && matched.some(test=>{
          const frame=test.actual?.frames?.[0];
          if (test.domain!=="color_contract" || test.audit_property!==id || test.read_key!=="color" ||
              test.actual?.frames?.length!==1 || frame.cluster!==0x0300 || frame.endpoint!==test.endpoint ||
              frame.manufacturer!==null || frame.command!==0 || frame.frame_type!==0 || frame.payload.length%2) return false;
          const attributes=new Set(Array.from({length:frame.payload.length/2},(_,i)=>frame.payload[i*2]+256*frame.payload[i*2+1]));
          return attributes.has(8) && (feature.path[0]==="color/color_xy" ? attributes.has(3) && attributes.has(4) :
            attributes.has(1) && (attributes.has(0) || attributes.has(0x4000)));
        });
      const relayQueryCases = direction==="get" && key==="state" && uniqueWireProperty
        ? ["unknown","cached"].map(scenario=>cases.find(test=>test.tuya_relay_query===scenario &&
          test.status==="intentional_extension" && test.extension?.category==="tuya_relay_state_query")) : [];
      const relayQueryVerified = relayQueryCases.length===2 && relayQueryCases.every(Boolean) &&
        relayQueryCases[0].endpoint===relayQueryCases[1].endpoint;
      const getComplete = philipsColorGet || standardColorGet || relayQueryVerified ||
        direction === "get" && uniqueWireProperty && matched.some(test=>test.domain === "get");
      const philipsState = direction==="state" && uniqueWireProperty && row.vendor==="Philips" &&
        ["state","brightness","effect","effect_speed"].includes(key) &&
        completePhilipsState(key,cases,observedBy,row.converters);
      const philipsSpeed = direction==="set" && uniqueWireProperty && row.vendor==="Philips" &&
        key==="effect_speed" && completePhilipsSpeed(cases);
      const philipsEffectColor=direction==="set" && uniqueWireProperty && row.vendor==="Philips" &&
        key==="effect_color" && completePhilipsEffectColor(cases,
          requirements.find(([,expose])=>expose.mqtt_property==="effect" && expose.endpoint===feature.endpoint)?.[1]);
      const philipsTemperatureState=direction==="state" && row.vendor==="Philips" && key==="color_temp" &&
        row.converters?.from.some(converter=>converter.cluster==="manuSpecificPhilips2");
      const philipsTemperatureComplete=!philipsTemperatureState || ["attributeReport","readResponse"].every(type=>{
        if (!Number.isInteger(feature.value_min) || !Number.isInteger(feature.value_max) ||
            feature.value_min<50 || feature.value_max>1000) return false;
        const inputs=new Set(cases.filter(test=>test.domain==="philips2_temperature_wire" &&
          test.message_type===type && test.status==="matched" && test.actual?.color_temp===test.input).map(test=>test.input));
        for (let raw=feature.value_min;raw<=feature.value_max;raw++) if (!inputs.has(raw)) return false;
        return [0,1,0xffff].every(raw=>inputs.has(raw));
      });
      const viaColorSet=direction==="set" && key==="color_temp" && row.vendor==="IKEA" &&
        cases.some(test=>test.ikea_via_color===true);
      const viaColorNegative=!viaColorSet || [false,true].every(initialOff=>failed.some(test=>
        test.audit_property===id && test.initial_off===initialOff && provenInvalidColorSet(test,key)));
      const temperature = uniqueWireProperty && philipsTemperatureComplete && viaColorNegative &&
        temperatureComplete(feature,direction,cases);
      const negativeEvidence = temperature && direction === "state" && key === "color_temp"
        ? unresolved.filter(provenTemperatureNegative) : [];
      const invalidSetEvidence = philipsColorValidSet || viaColorSet && temperature ? failed.flatMap(test=>{
        if (test.audit_property!==id) return [];
        const evidence=provenInvalidColorSet(test,feature.path[0]);
        if (!evidence) return [];
        provenRejections.add(test);
        return [{name:test.name,...evidence}];
      }) : [];
      const gradientVerified=row.vendor==="Philips" && uniqueWireProperty && gradientCoverage(key,direction,cases);
      const ikeaConfigVerified=uniqueWireProperty && ikeaConfigComplete(row,feature,direction,cases);
      const meterVerified=direction==="state" && uniqueWireProperty && innrMeterComplete(row,feature,cases);
      const iasWaterLeakVerified=direction==="state" && key==="water_leak" && row.vendor==="IKEA" &&
        ["attributeReport","readResponse","commandStatusChangeNotification"].every(type=>{
          const values=new Set(cases.filter(test=>test.domain==="ias_alarm1_contract" && test.message_type===type &&
            test.cluster===0x0500 && test.status==="matched" && Number.isInteger(test.input) && test.input>=0 && test.input<=0xffff &&
            test.actual?.water_leak===Boolean(test.input&1)).map(test=>test.input));
          return values.size===65536;
        });
      const legacyIasNotification=direction==="state" && uniqueWireProperty &&
        legacyIasOccupancyProof(key,cases,row.converters);
      const legacyIasBatteryAlarm=legacyIasNotification && key==="battery_low" &&
        observedBy.length===2 && legacyBatteryAlarmProof(cases,row.converters);
      const legacyIasVerified=legacyIasNotification &&
        (key==="battery_low" ? legacyIasBatteryAlarm : observedBy.length===1);
      const gradientEvidence=gradientVerified && direction==="set" ? [...failed,...unresolved].flatMap(test=>{
        const rule=gradientNegative(test,key,feature);
        if (!rule) return [];
        provenRejections.add(test);
        return [{name:test.name,rule,strict_status:test.status,expected:test.expected,actual:test.actual}];
      }) : [];
      const gradientEquivalence=gradientVerified && direction==="set" ? failed.flatMap(test=>{
        if (!["gradient_scale","gradient_offset"].includes(key) || test.gradient_case!=="native-effect" ||
            test.functional_equivalence?.category!=="philips2_disjoint_effect_and_gradient_params") return [];
        provenRejections.add(test);
        return [{name:test.name,...test.functional_equivalence,expected:test.expected,actual:test.actual}];
      }) : [];
      const meterNegativeEvidence=meterVerified ? failed.flatMap(test=>{
        const rule=meterCalibrationNegative(test,key);
        if (!rule) return [];
        provenRejections.add(test);
        return [{name:test.name,rule,expected:test.expected,actual:test.actual}];
      }) : [];
      const units=direction==="state" && key==="temperature_units" && uniqueWireProperty && row.temperature_units_contract;
      const unitsVerified=units && units.message_types.every(type=>["celsius","fahrenheit"].every((unit,raw)=>
        matched.some(test=>test.message_type===type && test.input===raw && test.actual.temperature_units===unit &&
          test.endpoint===units.endpoint && test.cluster===units.cluster && test.property_producers?.[key]?.[0]===units.producer)));
      const batteryProof=direction==="state" && key==="battery" && uniqueWireProperty &&
        zclBatteryProof(cases,row.converters,row.legacy_ias_battery);
      const measurement = direction === "state" && uniqueWireProperty && row.measurement_contracts?.[key];
      const measurementVerified = measurement && measurement.message_types.every(type =>
        matched.some(test => test.message_type === type && test.endpoint === measurement.endpoint &&
          test.cluster === measurement.cluster && test.property_producers?.[key]?.length === 1 &&
          test.property_producers[key][0] === measurement.producer));
      if (measurementVerified && measurement.invalid_sentinel!=null) {
        for (const test of failed) {
          if (test.input===measurement.invalid_sentinel && test.cluster===measurement.cluster &&
              test.endpoint===measurement.endpoint && measurement.message_types.includes(test.message_type) &&
              isDeepStrictEqual(test.expected,{[key]:test.input/100}) && isDeepStrictEqual(test.actual,{})) {
            provenRejections.add(test);

          }
        }
      }
      if (batteryProof) for (const test of batteryProof) provenRejections.add(test);
      const tuyaState=direction!=="state" ? undefined : row.legacy_relay_channels
        ? (legacyRelayStateProof(feature,cases,row.legacy_relay_channels) ? [] : undefined)
        : tuyaStateProof(feature,cases,row.converters,
        row.tuya_numeric_binary_contracts,row.legacy_tuya_sensor);
      const tuyaSet=direction==="set" && tuyaSteppedSetProof(feature,cases,expandedTuya.get(id));
      const relayEvidence=direction==="set" && relaySetEvidence(feature,cases);
      if (row.legacy_relay_channels && relayEvidence && legacyToggleProof(feature,cases,relayEvidence)) {
        relayEvidence.legacy_toggle=true;
        relayEvidence.toggle_verified=true;
        relayEvidence.toggle_cases=cases.filter(t=>t.tuya_toggle_case).map(t=>t.name);
        for (const t of failed) if (t.tuya_toggle_case) provenRejections.add(t);
      }
      const tuyaNegatives=new Set(tuyaState);
      for (const test of tuyaNegatives) if (test.status==="different") provenRejections.add(test);
      const blockingFailures = failed.filter(test=>!provenRejections.has(test));
      const blockingUnverified = unresolved.filter(test=>!provenRejections.has(test) && !tuyaNegatives.has(test)).length - negativeEvidence.length;
      const status = blockingFailures.length ? "different" : blockingUnverified ? "unverified" :
        timerVerified || sceneState || valveState || valveBytes || weekVerified || booleanComplete || uint8Complete || unitsVerified || wallActions || sonoffGrid || finiteSetComplete || relayEvidence?.toggle_verified || brightnessComplete || getComplete || temperature || philipsState || philipsSpeed || philipsEffectColor || philipsColorState || gradientVerified || ikeaConfigVerified || meterVerified || batteryProof || measurementVerified || iasWaterLeakVerified || legacyIasVerified || tuyaState || tuyaSet || philipsColorValidSet && invalidSetEvidence.length>0 ? "verified" : matched.length ? "sampled_match" : "untested";
      entry.directions[direction] = {status,passed:matched.length,failed:failed.length,unverified:unresolved.length,
        ...(timerVerified && {timer_domain:row.scene_timers[key]}),
        ...(sceneState && {scene_wire_cases:sceneState.count,safely_filtered:sceneState.exceptions.length,
          strict_status:sceneState.exceptions.length?"unverified":"matched"}),
        ...(unitsVerified && {temperature_units_domain:units}),
        ...(valveState && {valve_state:valveState,strict_status:failed.length?"different":unresolved.length?"unverified":"matched"}),
        ...(valveBytes && {raw_bytes_verified:512,reserved_rejections:valveBytes.length}),
        ...(weekVerified && {weekly_round_trip_verified:true}),
        ...(wallActions && {wall_actions_verified:true}),
        ...(sonoffGrid && {numeric_grid_verified:true}),
        ...(temperature && {physical_range_verified:true}),
        ...(philipsColorState && {color_wire_contract_verified:true}),
        ...(philipsColorValidSet && {valid_color_commands_verified:true}),
        ...(gradientVerified && {gradient_contract_verified:true}),
        ...(gradientVerified && key==="gradient_style" && direction==="set" && {strict_extension:"cached_gradient_style"}),
        ...(gradientEvidence.length && {strict_status:failed.length ? "different" : "unverified",gradient_negative_evidence:gradientEvidence}),
        ...(gradientEquivalence.length && {strict_status:"different",functional_equivalence:gradientEquivalence}),
        ...(meterNegativeEvidence.length && {strict_status:"different",meter_calibration_evidence:meterNegativeEvidence}),
        ...(batteryProof && {...(batteryProof.length>0 && {strict_status:"different"}),zcl_battery_verified:true,
          reserved_battery_values_rejected:batteryProof.length}),
        ...(measurementVerified && {raw_measurement_contract:measurement}),
        ...(tuyaState && {tuya_wire_verified:true}),
        ...(tuyaSet && {tuya_stepped_write_verified:true}),
        ...(legacyIasNotification && {ias_notification_verified:true}),
        ...(legacyIasBatteryAlarm && {ias_battery_alarm_verified:true}),
        ...(relayEvidence && {tuya_relay:relayEvidence,
          ...(relayEvidence.toggle_verified && {strict_status:"different"})}),
        ...(relayQueryVerified && {strict_status:"unverified",tuya_relay_query_cases:relayQueryCases.map(test=>test.name)}),
        ...(tuyaNegatives.size && {strict_status:[...tuyaNegatives].some(test=>test.status==="different") ? "different" : "unverified",tuya_reference_rejections:tuyaNegatives.size}),
        ...(invalidSetEvidence.length && {strict_status:"different",invalid_set_evidence:invalidSetEvidence}),
        ...(negativeEvidence.length && {strict_status: "unverified",
          reference_exceptions:negativeEvidence.map(test=>({name:test.name,input:test.input,message_type:test.message_type,
            reason:test.reason,evidence:test.functional_validation}))})};
      if (status === "different")
        differences.push({property:id,direction,cases:blockingFailures.map(test=>test.name)});
      if (status !== "verified" && status !== "different") untested.push({property:id,direction,status});
    }
    coverage.push(entry);
  }
  for (const test of [...inbound,...outbound].filter(test=>test.status==="different" && !provenRejections.has(test))) {
    if (!differences.some(item=>item.cases.includes(test.name)))
      differences.push({property:test.audit_property ?? test.feature ?? null,direction:test.read_key?"get":test.data?"state":"set",cases:[test.name]});
  }
  const inactiveInching=inactiveInchingProof(row,inbound);
  const fromSeen = new Set(inbound.filter(test=>test.status === "matched" && !test.isolated_inching_codec && test.domain!=="tuya_inching_codec").flatMap(test=>test.converter_indices ?? []));
  const toSeen = new Set(outbound.filter(test=>test.status === "matched").flatMap(test=>test.converter_indices ?? []));
  if (inactiveInching) fromSeen.add(inactiveInching.converter);
  const fromUntested = row.converters?.from.filter(converter=>!fromSeen.has(converter.index)) ?? [];
  const backlight=shadowedBacklight(row,coverage,outbound);
  const toUntested = row.converters?.to.filter(converter=>converter.required&&!toSeen.has(converter.index)
    && converter.index!==backlight?.shadowed) ?? [];
  const prerequisites = [];
  if (row.inching_channels && !inchingProof(row.inching_channels,inbound.filter(t=>t.domain==="tuya_inching_report")))
    prerequisites.push("Incomplete Tuya inching report coverage");
  const snapshotEndpoint=tuyaSnapshotEndpoint(row.setup);
  const snapshots=outbound.filter(test=>test.tuya_snapshot);
  const snapshotRead=(scenario)=>snapshots.some(test=>{
    const frame=test.actual?.frames?.[0];
    return test.tuya_snapshot===scenario && test.status==="intentional_extension" &&
      test.extension?.category==="tuya_read_only_initial_snapshot" && test.actual.frames.length===1 &&
      frame.endpoint===snapshotEndpoint && frame.cluster===0xef00 && frame.command===3 &&
      frame.manufacturer===null && frame.frame_type===1 && frame.payload.length===0;
  });
  const requiredStates=coverage.filter(feature=>feature.directions.state);
  const snapshotVerified=snapshotEndpoint!==undefined && row.lifecycle_validation?.scope==="tuya_dp_registry_only" &&
    requiredStates.length>0 && requiredStates.every(feature=>feature.directions.state.status==="verified" &&
      feature.directions.state.tuya_wire_verified) && snapshotRead("cold") && snapshotRead("missing") &&
    snapshots.some(test=>test.tuya_snapshot==="complete" && test.status==="matched" && test.actual.frames.length===0);
  const iasScenarios=row.setup?.ias_interview_comparison ?? [];
  const iasTimeout=row.setup?.ias_interview_timeout;
  const iasInterviewVerified=row.legacy_ias_battery && row.setup?.status==="different" &&
    row.setup.error==null && row.setup.populated==null && row.setup.unknown_reads?.length===0 &&
    row.setup.missing?.length===0 && row.setup.order_differences?.length===0 &&
    row.setup.classified_additional?.length===1 &&
    row.setup.classified_additional[0].category==="controller_interview_scope" &&
    row.setup.classified_additional[0].operation.kind==="ias_enroll" &&
    row.setup.classified_additional[0].operation.cluster===0x0500 &&
    row.setup.classified_additional[0].operation.endpoint===row.setup.reference_ias_interview?.endpoint &&
    ["already_enrolled","initial_enrollment","wrong_coordinator","delayed_confirmation"]
      .every(scenario=>iasScenarios.some(test=>test.scenario===scenario && test.matched===true)) &&
    iasTimeout?.confirmed===false && isDeepStrictEqual(iasTimeout.operations,["read","write","command","read","read","read"]);
  if (!row.exposes) prerequisites.push("Upstream definition or exposes unresolved");
  const matchingBatteryExposes = row.legacy_tuya_sensor &&
    row.dynamic_exposes_validation?.scope === "legacy_tuya_battery_manufacturer_predicate";
  const fingerprintExposes = row.dynamic_exposes_validation?.scope === "tuya_fingerprint_expose_predicate" &&
    row.dynamic_exposes_validation.hidden_features.every(([id,feature])=>
      tuyaStateProof(feature,inbound.filter(test=>test.audit_property===id),row.converters));
  const valveFirmware=row.model==="TRVZB" && row.vendor==="SONOFF" &&
    row.dynamic_exposes_validation?.scope==="sonoff_screen_firmware" &&
    isDeepStrictEqual(row.dynamic_exposes_validation.variants,
      ["1.3.9","1.4.0","1.4.9","?"].map(firmware=>({firmware,matched:true})));
  if (row.dynamic_exposes && !matchingBatteryExposes && !fingerprintExposes && !valveFirmware || row.context_conflict)
    prerequisites.push("Device-dependent exposes or matching require additional scenarios");
  if (row.source !== "generated") prerequisites.push("Packed profile is shadowed by another source");
  const sleepySetup=sleepySetupContract(row,inbound,outbound);
  const batteryExtension=Boolean(sleepySetup && batteryAccessExtension(row,coverage));
  const availabilityVerified=hueAvailabilityVerified(row);
  if (!["sampled_match","not_applicable"].includes(row.setup?.status) && !snapshotVerified && !iasInterviewVerified && !availabilityVerified && !sleepySetup)
    prerequisites.push("Configure/reporting/binding differ or remain incompletely simulated");
  if (row.converters?.on_event && row.lifecycle_validation?.verified !== true) prerequisites.push("Manufacturer onEvent paths lack device-level validation");
  if (row.converters?.ota && row.ota_validation?.simulation_verified !== true)
    prerequisites.push("OTA behavior lacks completed simulation coverage");
  if (fromUntested.length || toUntested.length) prerequisites.push("One or more converters have no matched test case");
  const intentionalExtensions = outbound.filter(test=>test.status === "intentional_extension")
    .map(test=>({case:test.name,...test.extension}));
  const verifiedGradientStyle=coverage.some(feature=>feature.id==='[null,"gradient_style"]' &&
    feature.directions.set?.status==="verified" && feature.directions.set.gradient_contract_verified);
  const verifiedToggleCases = new Set(coverage.flatMap(feature=>
    feature.directions.set?.status === "verified" ? feature.directions.set.tuya_relay?.toggle_cases ?? [] : []));
  const verifiedQueryCases = new Set(coverage.flatMap(feature=>
    feature.directions.get?.status === "verified" ? feature.directions.get.tuya_relay_query_cases ?? [] : []));
  if (intentionalExtensions.some(extension=>
    !(extension.category==="cached_gradient_style" && verifiedGradientStyle) &&
    !(extension.category==="tuya_relay_toggle" && verifiedToggleCases.has(extension.case)) &&
    !(extension.category==="tuya_relay_state_query" && verifiedQueryCases.has(extension.case)) &&
    !(extension.category==="tuya_read_only_initial_snapshot" && snapshotVerified)))
    prerequisites.push("Verified Zhub extension has no equivalent standalone reference behavior");
  const blockers = [
    ...(row.exposes && ((row.exposes.matching.length !== row.exposes.total && !batteryExtension) || row.exposes.duplicates.zhub.length) ? ["Exposes mismatch"] : []),
    ...prerequisites,
    ...(untested.length ? ["Incomplete converter coverage"] : []),
    ...(differences.length ? ["Converter differences"] : []),
  ];
  const fully = row.exposes?.total > 0 && (row.exposes.matching.length === row.exposes.total || batteryExtension) &&
    !row.exposes.duplicates.zhub.length && !differences.length && !untested.length && !prerequisites.length;
  const status = fully ? "Fully Supported" : differences.length || row.setup?.status === "different" ? "Differences found" :
    inbound.length || outbound.length ? "Partially validated" : "Unverified";
  return {
    ...(inactiveInching && {inactive_inching:inactiveInching}),
    ...(backlight && {shadowed_backlight:backlight}),
    commissioning_note:commissioningEvidence(row),
    status, simulated:true, physical_hardware:"not_tested", prerequisites, blockers,
    coverage, untested, differences, intentional_extensions:intentionalExtensions, unexercised_converters:{from:fromUntested,to:toUntested},
    ...(iasInterviewVerified && {ias_interview_functional_validation:{strict_status:"different",
      scope:"legacy_ias_controller_interview",scenarios:iasScenarios,zhub_timeout:iasTimeout}}),
    ...(sleepySetup && {configure_functional_validation:sleepySetup}),
    ...(batteryExtension && {verified_extra_get:"battery"}),
    ...(availabilityVerified && {configure_functional_validation:{scope:"optional_availability_reporting",
      strict_status:"different",operations:row.setup.reporting_comparison.operations.length}}),
    ...(snapshotVerified && {configure_functional_validation:{scope:"tuya_read_only_initial_snapshot",
      strict_status:"different",cases:snapshots.map(({name,status})=>({name,status}))}}),
    cases:{inbound:inbound.length,outbound:outbound.length,
      passed:[...inbound,...outbound].filter(test=>test.status==="matched").length,
      different:[...inbound,...outbound].filter(test=>test.status==="different").length,
      unverified:[...inbound,...outbound].filter(test=>test.status==="unverified").length},
  };
}

function featureName(id) {
  if (!id) return "unknown property";
  if (!id.startsWith("[")) return id;
  const [endpoint,...path] = JSON.parse(id);
  return path.join(".") + (endpoint ? " @ "+endpoint : "");
}

export function summarize(rows) {
  const totals = list => {
    const comparable = list.filter(row=>row.exposes);
    const expected = comparable.reduce((sum,row)=>sum+row.exposes.total,0);
    const matched = comparable.reduce((sum,row)=>sum+row.exposes.matching.length,0);
    return {profiles:list.length, compared:comparable.length, unresolved:list.length-comparable.length,
      expected_features:expected, matched_features:matched, exposes_percentage:percent(matched,expected),
      exact_exposes:comparable.filter(row=>row.exposes.matching.length===row.exposes.total&&!row.exposes.duplicates.zhub.length).length,
      fully_supported:list.filter(row=>row.behavior.status==="Fully Supported").length,
      converter_profiles_with_cases:list.filter(row=>row.behavior.cases.inbound+row.behavior.cases.outbound>0).length,
      physical_hardware_tested:0};
  };
  const brands = Object.entries(Object.groupBy(rows,row=>row.vendor))
    .map(([vendor,list])=>({vendor,...totals(list)})).sort((a,b)=>b.profiles-a.profiles || a.vendor.localeCompare(b.vendor));
  const issues = new Map();
  const count = (key,row) => {
    if (!issues.has(key)) issues.set(key,new Set());
    issues.get(key).add(fingerprint(row));
  };
  for (const row of rows) {
    for (const issue of row.exposes?.missing ?? []) count("Missing expose / "+issue.expected.path[0],row);
    for (const issue of row.exposes?.different ?? [])
      for (const difference of issue.differences) count("Expose "+difference.field+" / "+issue.expected.path[0],row);
    for (const converter of row.behavior.unexercised_converters.from)
      count(`Untested inbound / ${converter.cluster} (${converter.types.join(", ")})`,row);
    for (const converter of row.behavior.unexercised_converters.to)
      count("Untested outbound / "+(converter.keys.join(", ") || "keyless converter"),row);
    for (const difference of row.behavior.differences)
      count(`Behavior ${difference.direction} / ${featureName(difference.property)}`,row);
    if (row.setup?.status === "different" || row.setup?.status === "incomplete") count("Configure / "+row.setup.status,row);
    for (const operation of row.setup?.missing ?? []) count(`Configure ${operation.kind} / 0x${operation.cluster.toString(16)}`,row);
  }
  const blockerCounts = new Map();
  for (const row of rows) {
    if (row.behavior.status === "Fully Supported") continue;
    const blockers = new Set(row.behavior.blockers ?? []);
    for (const blocker of blockers) {
      const count = blockerCounts.get(blocker) ?? {blocker,affected:0,only_blocker:0};
      count.affected++;
      if (blockers.size === 1) count.only_blocker++;
      blockerCounts.set(blocker,count);
    }
  }
  const configure = Object.groupBy(rows,row=>row.setup?.status ?? "unresolved");
  return {...totals(rows),brands,blockers:[...blockerCounts.values()].sort((a,b)=>b.affected-a.affected),
    configure:Object.fromEntries(Object.entries(configure).map(([status,profiles])=>[status,profiles.length])),
    priorities:[...issues].map(([issue,ids])=>({issue,affected_profiles:ids.size}))
    .sort((a,b)=>b.affected_profiles-a.affected_profiles || a.issue.localeCompare(b.issue))};
}

function cell(value) {
  return String(value ?? "").replaceAll("|","\\|").replaceAll("<","&lt;")
    .replace(/[\u0000-\u001f\u007f]+/g," ");
}
const table = (headers,rows) => [
  "| "+headers.join(" | ")+" |",
  "| "+headers.map(()=> "---").join(" | ")+" |",
  ...rows.map(row=>"| "+row.map(cell).join(" | ")+" |"),
].join("\n");

function profileResult(row) {
  return {model:row.reference?.model ?? row.model,zigbee_model:row.model,
    manufacturer:row.manufacturer,vendor:row.vendor,status:row.behavior.status,blockers:row.behavior.blockers};
}

export function describeNewTuyaProfiles(rows, additions) {
  const newIds=new Set(additions.map(fingerprint));
  return rows.filter(row=>(row.vendor==="Tuya" || row.tuya_datapoints) && newIds.has(fingerprint(row))).map(profileResult);
}

export function compareExpandedCoverage(baseline, current, vendor) {
  const scoped = report=>report.profiles.filter(row=>row.vendor===vendor);
  const beforeRows=scoped(baseline), afterRows=scoped(current);
  const before=beforeRows.filter(row=>row.behavior.status==="Fully Supported");
  const after=afterRows.filter(row=>row.behavior.status==="Fully Supported");
  const priorIds=new Set(before.map(fingerprint)), currentIds=new Set(after.map(fingerprint));
  const priorProfiles=new Set(beforeRows.map(fingerprint)), currentProfiles=new Set(afterRows.map(fingerprint));
  const describe=row=>({model:row.reference?.model ?? row.model,
    zigbee_model:row.model,manufacturer:row.manufacturer,vendor:row.vendor});
  return {
    before:before.length,after:after.length,
    catalog_before:baseline.catalog_version,catalog_after:current.catalog_version,
    added_profiles:afterRows.filter(row=>!priorProfiles.has(fingerprint(row)))
      .map(profileResult),
    removed_profiles:beforeRows.filter(row=>!currentProfiles.has(fingerprint(row))).map(describe),
    gained:after.filter(row=>!priorIds.has(fingerprint(row))).map(describe),
    lost:before.filter(row=>!currentIds.has(fingerprint(row))).map(describe),
  };
}

export function markdown(report) {
  const {summary:s,profiles,provenance,case_totals:cases} = report;
  const expansion=profiles.flatMap(row=>(row.coverage_expansion ?? []).map(gap=>({row,gap})));
  const gradientProfiles=profiles.filter(row=>row.behavior.coverage.some(feature=>
    feature.directions.set?.gradient_contract_verified));
  const gradientCount=(field)=>gradientProfiles.reduce((count,row)=>count+row.behavior.coverage.reduce(
    (total,feature)=>total+(feature.directions.set?.[field]?.length??0),0),0);
  const ikeaValidated=profiles.filter(row=>row.vendor==="IKEA" &&
    row.lifecycle_validation?.verified && row.lifecycle_validation.scenarios?.length).length;
  const relayRows=profiles.flatMap(row=>row.behavior.coverage.flatMap(feature=>{
    const proof=feature.directions.set?.tuya_relay;
    return proof ? [[row.model,row.manufacturer ?? "",proof.channel ?? "state",proof.endpoint,proof.dp,
      "ON/OFF matched",proof.legacy_toggle ? "Verified inversion and unknown-state rejection (reference always sends OFF)" : proof.toggle_verified ? "Verified Zhub extension" :
        proof.toggle_rejected_by_both ? "Rejected by both" : "Unverified"]] : [];
  }));
  return [
    "# Exposes and converter validation",
    ...(report.audit_vendor ? [`Scope: ${report.audit_vendor}. The packed catalog contains ${report.catalog_profile_count} profiles.`] : []),
    ...(report.audit_profile_filter?.fingerprints ? [
      `Fingerprint filter: ${report.audit_profile_filter.fingerprints.length} selected profiles.`,
    ] : []),
    `Catalog ${report.catalog_version}. Upstream ${provenance.commit}, converters ${provenance.converter}, herdsman ${provenance.herdsman}.`,
    `**${s.compared}/${s.profiles}** profiles compared, **${s.matched_features}/${s.expected_features}** reference fields matched (${number(s.exposes_percentage)}). **${s.exact_exposes}** profiles have exact Exposes parity, **${s.fully_supported}** satisfy the modeled converter criteria, **0** physically tested.`,
    `Generated checks: ${cases.inbound} inbound and ${cases.outbound} outbound. ${cases.matched} matched, ${cases.different} differed and ${cases.unverified} were unverified. Both converters explicitly rejected ${cases.matched_rejection ?? 0} cases without sending frames. Zhub intentional extensions verified independently: ${cases.intentional_extension ?? 0}.`,
    ...(profiles.some(r=>r.behavior?.inactive_inching || r.behavior?.shadowed_backlight) ? [
      `Tuya routing checks covered ${profiles.filter(r=>r.behavior?.inactive_inching).length} profiles with inactive inching and ${profiles.filter(r=>r.behavior?.shadowed_backlight).length} with a shadowed backlight writer. Matched checks include ${profiles.reduce((n,r)=>n+(r.behavior?.inactive_inching?.isolated_codec_cases??0),0)} isolated codec vectors. Those vectors do not demonstrate device support for timed switching.`] : []),
    `Configure scenarios: ${s.configure.sampled_match ?? 0} sampled matches, ${s.configure.different ?? 0} differences, ${s.configure.incomplete ?? 0} incomplete, ${s.configure.not_applicable ?? 0} without expected operations.`,
    ...report.profiles.flatMap(row=>row.setup?.reporting_comparison?.scope==="optional_availability_reporting"
      ? [`${row.model}: ${row.setup.reporting_comparison.operations.length} bind/report operations matched byte-for-byte with optional availability reporting enabled. Default Configure still differs.`]
      : []),
    ...profiles.filter(row=>row.behavior.verified_extra_get).map(row=>
      `${row.model}: functional coverage includes verified battery GET beyond the reference STATE permission. Strict Exposes and default commissioning remain different.`),
    ...profiles.filter(row=>row.behavior.coverage?.some(c=>c.directions.state?.valve_state)).map(row=>
      `${row.model}: functional checks retain legacy MQTT keys, reject unsupported heat-only modes and validate stage bits independently. Raw 0x000c means heat stage 2 plus fan in ZCL, while the reference returns cool. See strict case counts above.`),
    ...profiles.filter(row=>row.behavior.commissioning_note).map(row=>row.model+": "+row.behavior.commissioning_note),
    ...profiles.filter(row=>row.battery_get_validation?.verified).map(row=>
      `${row.model}: extra battery GET verified against the ZCL Read Attributes frame. Reference access remains STATE-only.`),
    "Comparisons use synthetic endpoints, fixed meter factors and selected raw values. Device-dependent data, custom hooks, radio timing and physical effects require separate tests. Additional Zhub features are listed without inflating the reference denominator.",
    "## Strict and functional evidence",
    table(["Category","Scenarios"],Object.entries(report.categories ?? {})),
    "Strict equality and independently verified extensions are separate. Invalid input, upstream faults and unanswered cases remain in the test denominator. Protocol contracts do not imply physical verification.",
    ...(profiles.some(row=>row.behavior.ias_interview_functional_validation) ? [
      `IAS controller interview: ${profiles.filter(row=>row.behavior.ias_interview_functional_validation).length} profiles with matching enrollment sequences. Zhub's bounded retry policy remains distinct from the reference.`,
    ] : []),
    ...(profiles.some(row=>row.behavior.configure_functional_validation?.scope==="tuya_read_only_initial_snapshot") ? [
      `Tuya startup snapshot: ${profiles.filter(row=>row.behavior.configure_functional_validation?.scope==="tuya_read_only_initial_snapshot").length} profiles verified with cold, missing and complete state. The read-only extra query remains a strict Configure difference.`,
    ] : []),
    ...(relayRows.length ? [
      "### Tuya relay SET evidence",
      table(["Model","Manufacturer","Channel","Zigbee endpoint","Datapoint","ON/OFF","TOGGLE"],relayRows),
    ] : []),
    `Philips Gradient: ${gradientProfiles.length} profiles with verified write contracts. ${gradientCount("functional_equivalence")} command sequences agree on decoded field values but differ in strict parity. ${gradientCount("gradient_negative_evidence")} negative or no-op cases have individual evidence. IKEA announce restoration: ${ikeaValidated} profiles verified with captured ZCL frames.`,
    ...(profiles.some(r=>r.lifecycle_validation || r.ota_validation) ? [
      "## Lifecycle and OTA policy",
      `Startup cluster registration and lifecycle verified for ${profiles.filter(r=>r.lifecycle_validation?.verified).length}/${profiles.filter(r=>r.lifecycle_validation).length} profiles with hooks.`,
      `OTA simulation verified for ${profiles.filter(r=>r.ota_validation?.simulation_verified).length}/${profiles.filter(r=>r.ota_validation).length} audited profiles. Physical firmware installation is tracked independently.`,
      `OTA selection with simulated queries: ${profiles.reduce((n,r)=>n+(r.ota_validation?.matched??0),0)}/${profiles.reduce((n,r)=>n+(r.ota_validation?.total??0),0)} matching decisions. Public manifest entries and synthetic index entries are distinguished per profile.`,
      ...(profiles.some(row=>row.ota_validation?.public_firmware) ? [
        `Tuya public firmware fixture: ${profiles.filter(row=>row.ota_validation?.public_firmware==="fixture_match").length} matching profiles and ${profiles.filter(row=>row.ota_validation?.public_firmware==="no_match_in_fixture").length} without a match. Synthetic offers verify selection behavior without contributing public firmware evidence.`,
      ] : []),
      table(["Model", "Feature", "Direction", "Declared mired range tested", "Functional result", "Strict result", "Reference exceptions"],
        profiles.flatMap(r=>r.behavior.coverage.flatMap(f=>Object.entries(f.directions)
          .filter(([,d])=>d.physical_range_verified)
          .map(([direction,d])=>[r.model,f.property,direction,"yes",d.status,d.strict_status ?? d.status,d.reference_exceptions?.length ?? 0])))),
    ] : []),
    ...(report.functional_color ? [
      "## Functional color evidence",
      table(["Behavior proven independently","Scenarios"],Object.entries(report.functional_color)),
      `${report.strict_color_reference_exceptions ?? 0} reference color-sync exceptions remain unverified in strict parity. A complete STATE contract can satisfy functional coverage when these negative inputs have independent wire evidence. Strict comparison results retain every exception.`,
    ] : []),
    ...(report.temperature_scenarios ? [
      "## Color temperature reports",
      table(["Input domain","Scenarios","Matched","Different","Unverified"],
        report.temperature_scenarios.map(row=>[row.domain,row.total,row.matched,row.different,row.unverified])),
      "Reported ranges come from profile metadata. Physical device limits require hardware confirmation; negative tests remain in strict coverage.",
    ] : []),
    ...(report.philips_power ? [
      "## Philips power-on behavior",
      table(["Checks","Matched","Different","Unverified"],Object.entries(report.philips_power)
        .map(([key,outcome])=>[key,outcome.matched??0,outcome.different??0,outcome.unverified??0])),
    ] : []),
    ...(() => {
      const evidence=profiles.flatMap(row=>row.behavior.coverage.flatMap(entry=>entry.directions.set?.invalid_set_evidence??[]));
      if (!evidence.length) return [];
      return [
        "## Independently verified SET rejections",
        "The functional assessment accepts these protocol or syntax rejections. Strict parity still counts each reference frame as a difference.",
        table(["Rule","Cases"],Object.entries(Object.groupBy(evidence,item=>item.rule)).map(([rule,items])=>[rule,items.length])),
      ];
    })(),
    "## Philips XY/HS checks",
    table(["Feature","STATE wire contract verified","Valid SET matrix verified","Strict SET differs"],
      ["color/color_xy","color/color_hs"].map(key=>{
        const entries=profiles.filter(row=>row.vendor==="Philips").flatMap(row=>row.behavior.coverage)
          .filter(entry=>JSON.parse(entry.id)[1]===key);
        return [key,entries.filter(entry=>entry.directions.state?.color_wire_contract_verified).length,
          entries.filter(entry=>entry.directions.set?.valid_color_commands_verified).length,
          entries.filter(entry=>(entry.directions.set?.strict_status ?? entry.directions.set?.status)==="different").length];
      })),
    ...(report.focused_validation ? [
      "## Focused validation",
      "These runs apply additional cases by the number of open directions in the baseline. A profile may appear in more than one run.",
      table(["Baseline open directions","Profiles","Scope"],report.focused_validation.map(row=>[
        row.baseline_open_directions.join(", "),row.profiles,row.scope])),
    ] : []),
    ...(expansion.length || report.coverage_comparison ? [
      "## Automated Tuya SET coverage",
      `Generated ${expansion.reduce((total,{gap})=>total+gap.generated,0)} extra cases across ${expansion.filter(({gap})=>gap.generated>0).length} matrices. ${expansion.filter(({gap})=>gap.generated===0).length} matrices could not be expanded.`,
      ...(report.coverage_comparison ? [
        `Fully Supported in simulation: ${report.coverage_comparison.before} → ${report.coverage_comparison.after}. Newly supported: ${report.coverage_comparison.gained.length}. Regressions: ${report.coverage_comparison.lost.length}.`,
        `Added Tuya fingerprints: ${report.coverage_comparison.added_profiles?.length ?? 0}. Removed: ${report.coverage_comparison.removed_profiles?.length ?? 0}.`,
        ...(report.coverage_comparison.added_profiles?.length ? [
          table(["New model","Manufacturer","Validation","Blocking checks"],
            report.coverage_comparison.added_profiles.map(row=>[row.model,row.manufacturer,row.status,row.blockers.join(", ")])),
        ] : []),
      ] : []),
      table(["Model","Manufacturer","Feature","Direction","Endpoint","DP","Generated","Result","Open reason"],
        expansion.map(({row,gap})=>[row.reference?.model ?? row.model,row.manufacturer,featureName(gap.property),
          gap.direction,gap.endpoint,gap.dp,gap.generated,gap.result?.status ?? "untested",gap.reason])),
    ] : []),
    ...(report.new_tuya_profiles?.length ? [
      "## New Tuya fingerprints in this build",
      table(["Model","Manufacturer","Validation","Blocking checks"],report.new_tuya_profiles.map(row=>
        [row.model,row.manufacturer,row.status,row.blockers.join(", ")])),
    ] : []),
    ...(report.newly_fully_supported ? [
      "## Newly Fully Supported in simulation",
      table(["Model","Manufacturer","Vendor"],report.newly_fully_supported.map(row=>[row.model,row.manufacturer??"",row.vendor])),
    ] : []),
    "## Work by affected profiles",
    table(["Finding","Profiles"],s.priorities.slice(0,25).map(p=>[p.issue,p.affected_profiles])),
    "## Fully Supported blockers",
    table(["Blocker","Affected profiles","Only blocker"],s.blockers.map(b=>[b.blocker,b.affected,b.only_blocker])),
    "## Brands",
    table(["Vendor","Profiles","Compared","Exact Exposes","Feature parity","Fully supported"],
      s.brands.map(b=>[b.vendor,b.profiles,b.compared,b.exact_exposes,number(b.exposes_percentage),b.fully_supported])),
    "## Profiles",
    table(["Model","Manufacturer","Total","Matched","Missing","Schema differences","Behavior differences","Unverified directions","Exposes parity","Converter status","Remaining blockers"], profiles.map(row=>[
      row.model,row.manufacturer,row.exposes?.total ?? "n/a",row.exposes?.matching.length ?? "n/a",
      row.exposes?.missing.map(item=>item.expected.path.join(".")).join(", ") ?? "reference unresolved",
      row.exposes?.different.map(item=>item.expected.path.join(".")+": "+item.differences.map(d=>d.field).join("/")).join(", "),
      [...new Set(row.behavior.differences.map(item=>`${featureName(item.property)} (${item.direction})`))].join(", "),
      row.behavior.untested.map(item=>`${featureName(item.property)} (${item.direction})`).join(", "),
      number(row.exposes?.percentage),row.behavior.status,(row.behavior.blockers ?? []).join(", ")])),
    "",
  ].join("\n\n");
}

// The canonical temperature and the compatibility MQTT keys must agree on
// every sample. The converter digest separately covers the entire wire domain.
export function valveStateContract(row,key,cases) {
  if (row.vendor!=="SONOFF" || row.model!=="TRVZB" || row.reference?.model!=="TRVZB") return;
  const numeric={
    local_temperature:[0,41,100,["temperature"]],
    occupied_heating_setpoint:[18,41,100,["setpoint","current_heating_setpoint"]],
    local_temperature_calibration:[16,40,10,["temperature_calibration"]],
  };
  const running=key==="running_state", mode=key==="system_mode";
  if (!running && !mode && !Object.hasOwn(numeric,key)) return;
  const [attr,type,scale,aliases]=numeric[key]??(running?[41,25]:[28,48]);
  const proof=row.measurement_contracts?.[key];
  if (scale && (!proof || proof.min!==(type===40?-128:-32768) || proof.max!==-proof.min-1 ||
      proof.cluster!==513 || proof.endpoint!==1 || !proof.sha256 ||
      !isDeepStrictEqual(proof.message_types,["attributeReport","readResponse"]))) return;
  const required=mode?Array.from({length:256},(_,i)=>i):running?
    [0,1,2,4,5,6,8,9,10,12,14,15,22,33,34,65,66,97,32768,32769,65535]:
    type===40?[-128,-125,0,127]:[-32768,-27316,-27315,-27314,-125,0,400,2153,3500,32767];
  const seen=new Set();
  const modes={0:"off",1:"auto",3:"cool",4:"heat",5:"emergency_heating",6:"precooling",7:"fan_only",8:"dry",9:"sleep"};
  const states={0:"idle",1:"heat",2:"cool",4:"fan_only",5:"heat",6:"cool",8:"heat",9:"heat",
    10:"cool",12:"cool",14:"cool",15:"cool",22:"cool",33:"heat",34:"cool",65:"heat",66:"cool",32768:"idle",32769:"heat"};
  for (const t of cases) {
    const raw=t.input, read=t.message_type==="readResponse";
    if (t.feature!==key || !Number.isInteger(raw) || t.endpoint!==1 || t.cluster!==513 ||
        (!read && t.message_type!=="attributeReport") || t.data[0]!==24 ||
        !isDeepStrictEqual(t.data.slice(2),[read?1:10,attr,0,...(read?[0]:[]),type,raw&255,...([25,41].includes(type)?[raw>>8&255]:[])])) return;
    let expected, actual;
    if (scale) {
      const value=raw/scale;
      expected=value < -273.15 ? {} : {[key]:value};
      actual={...expected};
      if (key in expected) {
        if (!isDeepStrictEqual(t.property_producers?.[key],[proof.producer])) return;
        for (const alias of aliases) actual[alias]=value;
      }
    } else {
      const reference=(mode?modes:states)[raw];
      expected=reference===undefined ? null : {[key]:reference};
      if (mode) actual=[0,1,4].includes(raw)?{system_mode:modes[raw]}:{};
      else {
        // ZCL 0x0029 is a bitmap, not an enum. 0x000c is second-stage
        // heat plus fan; keep the reference's 'cool' in the strict report.
        if ([0,32768].includes(raw)) actual={heating:false,running_state:"idle"};
        else if ([1,5,8,9,12,33,65,32769].includes(raw)) actual={heating:true,running_state:"heat"};
        else actual={};
      }
      if (!expected && !t.reason?.startsWith("Key '"+raw+"' not found in:")) return;
    }
    const status=expected===null?"unverified":isDeepStrictEqual(expected,actual)?"matched":"different";
    if (t.status!==status || !isDeepStrictEqual(t.actual,actual) || !isDeepStrictEqual(t.expected,expected)) return;
    seen.add(t.message_type+"/"+raw);
  }
  if (required.every(raw=>["readResponse","attributeReport"].every(msg=>seen.has(msg+"/"+raw))))
    return {attribute:attr,samples:seen.size,wire_values:scale?proof.max-proof.min+1:required.length,
      scope:scale?"canonical_and_legacy_mqtt":mode?"heating_modes_only":"heating_stage_bitmap"};
}

// STATE is mandatory. An additional GET must be demonstrated on the same
// endpoint and must not change range, units, write access or STATE decoding.
export function batteryAccessExtension(row,coverage) {
  const e=row.exposes, g=row.battery_get_validation;
  if (!e || !g?.verified || e.missing.length || e.different.length!==1 ||
      e.matching.length+1!==e.total || g.endpoint!==1 || g.cluster!==1 ||
      !isDeepStrictEqual(g.wire,[0,7,0,33,0])) return false;
  const {expected,actual,id}=e.different[0];
  const state=coverage.find(c=>c.id===id)?.directions.state;
  return id==='[null,"battery"]' && expected.mqtt_property==="battery" && expected.access===1 &&
    expected.type==="numeric" && expected.unit==="%" && expected.value_min===0 && expected.value_max===100 &&
    isDeepStrictEqual(actual,{...expected,access:5}) && state?.status==="verified" && state.zcl_battery_verified===true;
}
