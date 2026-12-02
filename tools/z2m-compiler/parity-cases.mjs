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
  return [...new Set(values)].map(value => {
    const wire = Buffer.alloc(size);
    if (signed) wire.writeIntLE(value,0,size);
    else wire.writeUIntLE(value,0,size);
    return {value,wire};
  });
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

export function buildCases(profile, mapped, schema, deviceType, Zcl, standard) {
  const inbound = [], outbound = [];
  const {model,manufacturer,endpoints:topology} = profile;
  const base = {model,manufacturer,topology,deviceType,catalogAudit:true,generated:true};
  const endpointMap = Object.fromEntries([...schema.features.values()].filter(f=>f.endpoint && f.endpoint_id != null)
    .map(f=>[f.endpoint,f.endpoint_id]));
  function pushInbound(feature, source, data, input, message_type, domain) {
    inbound.push({...base,name:`${model}/${feature.key}/EP${source.endpoint}/${message_type}/${input}`,endpoint:source.endpoint,
      cluster:source.cluster,feature:feature.key,data,input,message_type,domain,meter_case:source.stateful || undefined,meter_factors:source.factors ?? undefined,
      ...(source.cluster === 0x0300 && source.attribute === 7 && {
        color_range:colorRange, temperature_domain:input === 0 || input === 0xffff ? "invalid_zcl" :
          input === 1 ? "unphysical_mired" : colorRange && (input < colorRange[0] || input > colorRange[1]) ? "outside_profile_range" : "reported_mired",
      })});
  }
  const zclSources = new Map();
  for (const converter of mapped.fromZigbee) {
    try {
      const id = Zcl.Utils.getCluster(converter.cluster,undefined,{}).ID;
      const types = zclSources.get(id) ?? new Set();
      for (const type of Array.isArray(converter.type) ? converter.type : [converter.type]) types.add(type);
      zclSources.set(id,types);
    } catch { /* named private clusters are covered only by explicit fixtures */ }
  }
  const tuya = topology.find(ep=>ep.in_clusters.includes(0xef00));
  if (tuya && mapped.fromZigbee.some(converter=>converter.type.includes("commandMcuVersionResponse"))) {
    for (const [application_version, version, firmware] of [[0x65,0x47],[0,0x47],[0x65,0],[0x65,0x47,"real-build"]]) {
      inbound.push({...base,name:`${model}/MCU firmware/${application_version}/${version}/${firmware ?? "unknown"}`,
        endpoint:tuya.id,cluster:0xef00,feature:"firmware",data:[0x19,0,0x11,2,0,version],
        application_version,firmware,message_type:"commandMcuVersionResponse",domain:"sample"});
    }
  }
  const ias = topology.find(ep=>ep.in_clusters.includes(0x0500));
  if (ias && mapped.fromZigbee.some(converter=>converter.cluster === "ssIasZone" &&
    converter.type.includes("commandStatusChangeNotification"))) {
    for (const status of [0,1,2,4,8,16,32,0x0100,0xffff]) {
      inbound.push({...base,name:`${model}/IAS notification/${status}`,endpoint:ias.id,cluster:0x0500,
        feature:"zone_status",data:[0x19,0,0,status&255,status>>8,0,23,0,0],input:status,
        message_type:"commandStatusChangeNotification",domain:"sample"});
    }
  }
  const colorTemp = profile.exposes.flatMap(expose=>expose.type === "light" ? expose.features : [])
    .find(expose=>expose.property === "color_temp");
  const colorRange = colorTemp && Number.isInteger(colorTemp.value_min) && Number.isInteger(colorTemp.value_max)
    ? [colorTemp.value_min, colorTemp.value_max] : undefined;
  // Exhaust the wire enum only for simple devices where this closes a real
  // coverage gap. Larger devices still need separate light/OTA/event contracts.
  const finiteLight = !mapped.ota && !mapped.onEvent &&
    [...schema.features.values()].every(feature=>["state","power_on_behavior","identify","brightness"].includes(feature.path[0]));
  const alreadyGenerated = new Set();
  const hasSwitch = profile.features.some(feature=>feature.key === "on");
  const levelEndpoint = topology.filter(ep => ep.in_clusters.includes(8));
  const brightnessExpose = [...schema.features.values()].find(feature=>feature.mqtt_property === "brightness" && !feature.endpoint);
  const standardBrightness = !mapped.ota && !mapped.onEvent && hasSwitch && levelEndpoint.length === 1 &&
    [1,undefined].includes(brightnessExpose?.value_step) && brightnessExpose?.value_max === 254 &&
    [0,1,2].includes(brightnessExpose.value_min) &&
    mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes("brightness")) === standard.light_onoff_brightness &&
    !mapped.meta?.moveToLevelWithOnOffDisable && !mapped.meta?.omitOptionalLevelAndColorParams &&
    typeof mapped.meta?.turnsOffAtBrightness1 !== "function" && typeof mapped.meta?.noOffTransitionWhenOff !== "function";

  for (const feature of profile.features) {
    const source = feature.source;
    if (source.kind === "remote_on_off") {
      for (const ep of topology.filter(ep=>ep.out_clusters.includes(6))) {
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
          if (source.cluster === 0x0300 && source.attribute === 7) {
            const required = new Set([153,250,370,454,500]);
            for (const limit of colorRange ?? [])
              if (limit >= 50 && limit <= 1000) required.add(limit);
            for (const value of required)
              if (!samples.some(sample=>sample.value === value))
                samples.push({value,wire:Buffer.from([value&255,value>>8])});
          }
          const wireProperty = [...schema.features.values()].find(expose =>
            expose.mqtt_property === (properties[feature.key] ?? feature.key) &&
            (expose.endpoint == null || endpointMap[expose.endpoint] === source.endpoint));
          const powerOn = wireProperty?.path[0] === "power_on_behavior" && source.cluster === 6 &&
            source.attribute === 0x4003 && !source.manufacturer && [0x20,0x30].includes(source.data_type);
          const brightness = wireProperty?.path[0] === "brightness" && source.cluster === 8 &&
            source.attribute === 0 && source.data_type === 0x20 && !source.manufacturer;
          const exhaustive = (finiteLight || standardBrightness) && (powerOn || brightness);
          const inputs = exhaustive ? Array.from({length:256},(_,value)=>({value,wire:[value]})) : samples;
          for (const {value,wire} of inputs) {
            pushInbound(exhaustive ? {...feature,key:wireProperty.mqtt_property} : feature,source,
              wireAttribute(source,wire,msg === "readResponse"),value,msg,exhaustive ? "uint8_complete" : source.data_type === 0x10 ? "boolean" : "sample");
          }
        }
      }
    }
    if (feature.access !== "write" && source.kind === "tuya" && [1,2,4].includes(source.dp_type)) {
      const dpSource = {...source,cluster:0xef00};
      const values = source.dp_type === 1 ? [0,1] : source.dp_type === 4 ? [0,1,2,255] : [0,1,125,-125,65535];
      for (const value of values) {
        const payload = Buffer.alloc(source.dp_type === 2 ? 4 : 1);
        if (source.dp_type === 2) payload.writeInt32BE(value);
        else payload[0] = value;
        pushInbound(feature,dpSource,[0x19,0,1,0,1,source.dp,source.dp_type,0,payload.length,...payload],value,"commandDataResponse","sample");
      }
    }
    const field = properties[feature.key] ?? feature.key;
    const candidates = [...schema.features.entries()].filter(([,expose])=>expose.path.length === 1 &&
      (expose.mqtt_property === field || expose.endpoint && field === `${expose.path[0]}_${expose.endpoint}`) &&
      (expose.endpoint == null || endpointMap[expose.endpoint] === source.endpoint || source.kind === "tuya"));
    for (const [property, expose] of candidates) {
      const key = expose.mqtt_property;
      const common = {...base,endpoint:source.endpoint,clusters:topology.find(ep=>ep.id===source.endpoint).in_clusters,
        audit_property:property,channel:expose.endpoint ?? undefined};
      if (expose.access & 4) {
        outbound.push({...common,name:`${model}/GET/${key}`,read_key:key,message:{},light:false,domain:"get",cached_meter_factors:source.stateful || undefined});
      }
      if (expose.access & 2 && feature.access !== "read") {
        if (!["attribute","tuya","command"].includes(source.kind)) continue;
        const light = !expose.endpoint && source.kind !== "tuya" && (source.light_effect || hasSwitch && ["state","brightness","color_temp"].includes(expose.path[0]));
        const isTemperature = ["color_temp","color_temp_startup"].includes(expose.path[0]);
        const referenceSet = mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes(expose.path[0]));
        if (isTemperature && !expose.endpoint && !mapped.ota && !mapped.onEvent &&
            !mapped.meta?.omitOptionalLevelAndColorParams && source.cluster === 0x0300 &&
            [standard.light_colortemp,standard.light_color_colortemp,standard.light_colortemp_startup].includes(referenceSet) &&
            referenceSet && colorRange?.[0] >= 50 && colorRange[1] <= 1000) {
          addStandardColorWrites(outbound,common,expose,profile,colorRange);
        }
        const values = outboundValues(expose);
        if (isTemperature) {
          values.push(...(expose.presets ?? []).map(({name})=>name));
          if (expose.path[0] === "color_temp_startup") values.push(65535);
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
          outbound.push({...common,color_range:isTemperature ? colorRange : undefined,name:`${model}/SET/${key}/${JSON.stringify(value)}`,message:{[key]:value},light,
            domain:["enum","binary"].includes(expose.type) ? "finite" : "sample"});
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
    const clusters = topology.find(ep=>ep.id === philips2).in_clusters;
    for (const [key,values] of [
      ["effect_speed",[-1,0,0.5,1,2,"bad"]],
      ["effect_color",["#ff4400",{x:0.61,y:0.3},{hue:30,saturation:80},"not-a-color"]],
    ]) {
      const id = JSON.stringify([null,key]);
      if (!schema.features.has(id)) continue;
      for (const initialEffect of key === "effect_color" ? [undefined,"candle"] : [undefined]) {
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
          outbound.push({...base,endpoint:philips2,clusters,audit_property:id,domain:"sample",light:false,
            philips_options:{},initial_effect:initialEffect,
            name:`${model}/Philips2/SET/${key}/${JSON.stringify(value)}/${initialEffect ?? "none"}`,message:{[key]:value}});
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
      const commands = [
        {gradient:colors,gradient_style:"linear"},
        {gradient:colors,gradient_style:"mirrored",transition:1.7},
        {gradient_style:"scattered"},
        {gradient:Array(9).fill("#663399")},
        {gradient:Array(10).fill("#663399")},
        {gradient_scale:0},{gradient_scale:31},{gradient_scale:1.125},
        {gradient_offset:0},{gradient_offset:31},{gradient_offset:0.125},
        ...(schema.features.get(JSON.stringify([null,"gradient_scene"]))?.values ?? []).map(gradient_scene=>({gradient_scene})),
      ];
      for (const message of commands) {
        const key = Object.keys(message)[0];
        outbound.push({...base,endpoint:philips2,clusters,audit_property:JSON.stringify([null,key]),light:false,
          domain:key === "gradient_scene" ? "finite" : "sample",
          name:`${model}/SET/${key}/${JSON.stringify(message)}`,message,
          initial_gradient:key === "gradient_style" ? colors : undefined,
          philips_options:["gradient_scale","gradient_offset"].includes(key) ? {} : undefined});
      }
      const gradientSamples = [
        ["linear with two colors",[0x40,0x01,10,0x20,0,0,0,0x00,0x00,0x00,0xff,0xff,0xff,16,0]],
        ["mirrored with scale and offset",[0x40,0x01,7,0x10,4,0,0,0x00,0x00,0x00,31,248]],
      ];
      for (const [name,blob] of gradientSamples) {
        for (const type of ["attributeReport","readResponse"])
          pushInbound({key:"gradient"},source,wireAttribute(source,[blob.length,...blob],type === "readResponse"),name,type,"sample");
      }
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
    const sample = (kind,mode,attributes,type="attributeReport") => {
      const read = type === "readResponse";
      const payload = ([id,ty,value])=>[id&255,id>>8,...(read?[0]:[]),ty,value&255,...(ty===0x21?[value>>8]:[])];
      pushInbound({key:kind},{endpoint:color.id,cluster:0x0300},
        [0x18,0,read?1:0x0a,...[ [8,0x30,mode],...attributes].flatMap(payload)],kind,type,"color_contract");
    };
    if (expectedXY) sample("color_xy",1,[[3,0x21,29491],[4,0x21,19661]]);
    if (expectedHS) sample("color_hs",0,[[0,0x20,90],[1,0x20,125]]);
    const referenceSet = mapped.toZigbee.find(converter=>converter.convertSet && converter.key?.includes("color"));
    if (!mapped.ota && !mapped.onEvent && !mapped.meta?.omitOptionalLevelAndColorParams &&
        [standard.light_color,standard.light_color_colortemp].includes(referenceSet) && referenceSet) {
      const add = (expose,label,value,transition)=>outbound.push({...base,endpoint:color.id,clusters:color.in_clusters,
        light:label!=="GET",domain:"color_contract",name:`${model}/${expose.path[0]}/${label}`,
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
      if (expectedXY) {
        if (expectedXY.access&4) add(expectedXY,"GET");
        if (expectedXY.access&2) {
          add(expectedXY,"xy",{x:0.3197,y:0.4213},1.25);
          add(expectedXY,"rgb","#663399",0.15);
          add(expectedXY,"rgb-array",{r:255,g:120,b:40},2.5);
          add(expectedXY,"xy-min",{x:0,y:0},0);
        }
      }
      if (expectedHS) {
        if (expectedHS.access&4) add(expectedHS,"GET");
        if (expectedHS.access&2) {
          add(expectedHS,"hs",{hue:270,saturation:89},1.25);
          add(expectedHS,"hue",{hue:280},0.15);
          add(expectedHS,"saturation",{saturation:67},0);
          add(expectedHS,"hsv",{hue:240,saturation:77,value:43},1);
        }
      }
    }
  }
  return {inbound,outbound};
}
