import {createHash} from "node:crypto";

// Verify the finite raw domain once per reference converter. Only the known
// standard handlers below can share the result across fingerprints.
export function measurementContracts(fromZigbee) {
  const specs = {
    temperature:["msTemperatureMeasurement", "measuredValue", -32768, 32767],
    humidity:["msRelativeHumidity", "measuredValue", 0, 65535],
    voltage:["genPowerCfg", "batteryVoltage", 0, 255],
  };
  const referenceDigests = new Map();
  return (native, mapped, alternate) => {
    if (!alternate || [mapped, alternate].some(definition =>
      definition.meta?.multiEndpoint || definition.meta?.battery?.voltageToPercentage != null)) return {};

    const result = {};
    for (const feature of native.features) {
      const proof = feature.source.measurement_contract;
      if (!proof || !Object.hasOwn(specs, feature.key)) continue;
      const {key} = feature;
      const [cluster, attribute, min, max] = specs[key];
      const converter = fromZigbee[key === "voltage" ? "battery" : key];
      if ([mapped, alternate].some(definition => {
        const handlers = definition.fromZigbee.filter(handler => handler.cluster === cluster);
        return handlers.length !== 1 || handlers[0] !== converter;
      })) continue;
      if (proof.min !== min || proof.max !== max || !Number.isInteger(feature.source.endpoint)) continue;

      if (!referenceDigests.has(key)) {
        const digests = converter.type.map(type => {
          const bytes = Buffer.alloc((max - min + 1) * 9);
          const data = {};
          const message = {type, data, endpoint:{ID:1}};
          for (let raw = min; raw <= max; raw++) {
            data[attribute] = raw;
            const value = converter.convert({}, message, undefined, {}, {})?.[key];
            if (value === undefined) continue;
            if (!Number.isFinite(value)) return null;
            const offset = (raw - min) * 9;
            bytes[offset] = 1;
            bytes.writeDoubleLE(value, offset + 1);
          }
          return createHash("sha256").update(bytes).digest("hex");
        });
        referenceDigests.set(key, digests);
      }
      const digests = referenceDigests.get(key);
      if (feature.source.endpoint === 1 && digests.length === 2 &&
          ["attributeReport", "readResponse"].every(type=>converter.type.includes(type)) &&
          digests.every(digest=>digest === proof.sha256)) {
        result[key] = {...proof, endpoint:feature.source.endpoint, cluster:feature.source.cluster,
          producer:mapped.fromZigbee.indexOf(converter), message_types:[...converter.type]};
      }
    }
    return result;
  };
}

// Replay the full 16-bit domains through the actual Modern Extend closures.
// Never reuse a closure digest across attribute names or device definitions.
export function sonoffMeasurements(native, mapped, device, clusters, Zcl) {
  const result={};
  for (const {key,source} of native.features) {
    const proof=source.measurement_contract;
    if (source.cluster===513) continue; // standard thermostat uses different MQTT names
    const timer=key==="temporary_mode_duration" && source.cluster===0xfc11 && source.attribute===0x6015 &&
      source.data_type===0x23 && proof?.min===0 && proof.max===86400;
    if (!proof || source.endpoint!==1 || source.manufacturer!=null || (!timer && proof.max-proof.min!==65535)) continue;
    const cluster=Zcl.Utils.getCluster(source.cluster,undefined,clusters);
    const attr=Object.values(cluster.attributes).find(a=>a.ID===source.attribute);
    if (!attr || attr.type!==source.data_type) continue;
    const handlers=mapped.fromZigbee.filter(c=>c.cluster===cluster.name);
    const invalid=source.attribute===0 ? ({1026:-32768,1029:65535})[source.cluster] : undefined;
    let producer;
    const types=["attributeReport","readResponse"];
    const complete=types.every(type=>{
      const data={}, bytes=Buffer.alloc((proof.max-proof.min+1)*9);
      const msg={type,cluster:cluster.name,data,device,endpoint:device.getEndpoint(1)};
      for (let raw=proof.min;raw<=proof.max;raw++) {
        data[attr.name]=raw;
        let count=0;
        for (const handler of handlers) {
          if (!handler.type.includes(type)) continue;
          const output=handler.convert(mapped,msg,()=>{throw Error("Unexpected publish")},{},{device,mapped,state:{}});
          if (output==null) continue;
          if (output.then || Object.keys(output).length!==1 || !Number.isFinite(output[key])) return false;
          if (producer!==undefined && producer!==handler) return false;
          producer=handler;
          count++;
          if (raw===invalid) {
            // ZCL MeasuredValue sentinel must not update the last measurement.
            if (output[key]!==raw/100) return false;
            continue;
          }
          const offset=9*(raw-proof.min);
          bytes[offset]=1;
          bytes.writeDoubleLE(output[key]===0 ? 0 : output[key],offset+1);
        }
        if (count===0 && key==="timer_mode_target_temp" && source.cluster===0xfc11 &&
            source.attribute===0x6016 && raw===0) continue;
        if (count!==1) return false;
      }
      return createHash("sha256").update(bytes).digest("hex")===proof.sha256;
    });
    if (complete) result[key]={...proof,endpoint:1,cluster:source.cluster,producer:mapped.fromZigbee.indexOf(producer),
      message_types:types,invalid_sentinel:invalid};
  }
  return result;
}

export function temperatureUnitsContract(native, mapped, device, clusters) {
  const field=native.features.find(f=>f.key==="temperature_units");
  if (!field?.source.units_domain || field.source.endpoint!==1 ||
      JSON.stringify(field.source.units_domain)!=='[[0,"celsius"],[1,"fahrenheit"]]') return;
  const attr=clusters.customSonoffSnzb02d?.attributes.temperatureUnits;
  if (attr?.ID!==7 || attr.type!==0x21) return;
  const handlers=mapped.fromZigbee.filter(c=>c.cluster==="customSonoffSnzb02d");
  let producer;
  for (const type of ["attributeReport","readResponse"]) {
    const msg={type,cluster:"customSonoffSnzb02d",device,endpoint:device.getEndpoint(1),data:{}};
    for (let raw=0;raw<=65535;raw++) {
      msg.data.temperatureUnits=raw;
      let handled=0;
      for (const handler of handlers) {
        if (!handler.type.includes(type)) continue;
        try {
          const out=handler.convert(mapped,msg,()=>{throw Error("Unexpected publish")},{},{device,mapped,state:{}});
          if (out==null) continue;
          if (raw>1 || Object.keys(out).length!==1 || out.temperature_units!==field.source.units_domain[raw][1]) return;
          if (producer && handler!==producer) return;
          producer=handler;
          handled++;
        } catch (error) {
          if (raw<2 || handler!==producer || error.message!=="Expected one of: 0, 1, got: '"+raw+"'") return;
          handled++;
        }
      }
      if (handled!==1) return;
    }
  }
  return {endpoint:1,cluster:0xfc11,attribute:7,producer:mapped.fromZigbee.indexOf(producer),
    matched_values:2,invalid_values:65534,message_types:["attributeReport","readResponse"]};
}

// Hash both upstream message paths independently, including invalid temperatures.
export function thermostatMeasurements(native,mapped,device,converter) {
  const producers=mapped.fromZigbee.filter(c=>c.cluster==="hvacThermostat" &&
    c.type.some(t=>["attributeReport","readResponse"].includes(t)));
  if (producers.length!==1 || producers[0]!==converter) return {};
  const result={};
  for (const [key,attr,name,property,min,max] of [
    ["temperature",0,"localTemp","local_temperature",-32768,32767],
    ["setpoint",18,"occupiedHeatingSetpoint","occupied_heating_setpoint",-32768,32767],
    ["temperature_calibration",16,"localTemperatureCalibration","local_temperature_calibration",-128,127],
  ]) {
    const source=native.features.find(f=>f.key===key)?.source, proof=source?.measurement_contract;
    if (source?.cluster!==513 || source.attribute!==attr || source.endpoint!==1 || source.manufacturer!==null ||
        proof?.min!==min || proof.max!==max) continue;
    const types=["attributeReport","readResponse"];
    if (types.every(type=>{
      if (!converter.type.includes(type)) return false;
      const bytes=Buffer.alloc((max-min+1)*9);
      const msg={type,data:{},device,endpoint:device.getEndpoint(1),cluster:"hvacThermostat"};
      for(let raw=min;raw<=max;raw++){
        msg.data[name]=raw;
        const out=converter.convert(mapped,msg,undefined,{},{device,mapped,state:{}});
        if (attr!==16 && raw < -27315 && !Object.keys(out??{}).length) continue;
        if (!Number.isFinite(out?.[property]) || Object.keys(out).length!==1) return false;
        const pos=(raw-min)*9;
        bytes[pos]=1;
        bytes.writeDoubleLE(out[property],pos+1);
      }
      return createHash("sha256").update(bytes).digest("hex")===proof.sha256;
    })) result[property]={...proof,producer:mapped.fromZigbee.indexOf(converter),message_types:types,endpoint:1,cluster:513};
  }
  return result;
}

// The channel suffix, endpoint and actual upstream converters are checked
// separately for each fingerprint. Raw states span uint16, SET stops at 12 h.
export async function sceneTimerContracts(native,mapped,device,tuya) {
  const result={};
  const setter=mapped.toZigbee.find(c=>c.key?.includes("countdown") && c.convertSet);
  if (!setter || setter!==tuya.tz.on_off_countdown) return result;
  const standard=tuya.modernExtend.tuyaOnOff({onOffCountdown:true}).fromZigbee;
  const readers=standard.slice(1,3).map(c=>mapped.fromZigbee.find(f=>f.cluster==="genOnOff" &&
    f.convert.toString()===c.convert.toString() && ["attributeReport","readResponse"].every(type=>f.type.includes(type))));
  if (readers.some(c=>!c) || readers[0]!==tuya.fz.on_off_countdown) return result;
  for (const {key,source} of native.features) {
    const proof=source.timer_domain;
    if (!proof || !source.tuya_countdown || source.cluster!==6 || source.attribute!==0x4001 ||
        source.data_type!==0x21 || source.manufacturer!=null || proof.endpoint!==source.endpoint ||
        proof.identity!==65536 || proof.encoded!==43201 || proof.rejected!==22335) continue;
    const ep=device.getEndpoint(source.endpoint);
    if (!ep) continue;
    const meta={device,mapped,state:{},options:{},message:{},endpoint_name:key==="countdown"?undefined:"l"+ep.ID};
    try {
      for (const [i,field] of ["onTime","offWaitTime"].entries()) {
        for (const type of ["attributeReport","readResponse"]) {
          const msg={device,endpoint:ep,type,cluster:"genOnOff",data:{}};
          for (let raw=0;raw<=65535;raw++) {
            msg.data[field]=raw;
            const output=readers[i].convert(mapped,msg,undefined,{},meta);
            if (output?.[key]!==raw || Object.keys(output).length!==1) throw Error(field+" at "+raw);
          }
        }
      }
      let sent=0;
      const entity={...ep,async command(cluster,command,data,options) {
        const seconds=meta.message.countdown;
        if (cluster!=="genOnOff" || command!=="onWithTimedOff" || options?.manufacturerCode!=null ||
            data.ctrlbits!==0 || data.ontime!==seconds || data.offwaittime!==seconds ||
            Object.keys(data).length!==3) throw Error("Unexpected timer frame at "+seconds);
        sent++;
      }};
      for (let seconds=0;seconds<=43200;seconds++) {
        meta.message.countdown=seconds;
        await setter.convertSet(entity,"countdown",seconds,meta);
        if (sent!==seconds+1) throw Error("Unexpected timer frame count at "+seconds);
      }
      result[key]={...proof,verified:true};
    } catch(error) { result[key]={verified:false,error:error.message}; }
  }
  return result;
}
