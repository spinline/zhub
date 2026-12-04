import {isDeepStrictEqual} from "node:util";

// This augments strict parity. A converter exception never becomes a match.
export function temperatureFunctionalEvidence(fixture, actual, withoutSync, attribute) {
  if (fixture.series || !Number.isInteger(fixture.input) || !withoutSync) return undefined;
  const raw = fixture.input;
  const published = withoutSync.color_temp;
  if (published !== raw || Object.hasOwn(actual, "color")) return undefined;
  const reserved = raw > attribute.max || Object.hasOwn(attribute.special ?? {}, raw);
  if (reserved && !Object.hasOwn(actual, "color_temp")) return "reserved_temperature_not_published";
  if (fixture.temperature_domain === "unphysical_mired" && !reserved &&
      isDeepStrictEqual(actual, {...withoutSync,color_mode:"color_temp"})) {
    return "raw_temperature_preserved_without_inventing_color";
  }
  return undefined;
}

export function addStandardColorWrites(outbound, common, expose, profile, range, exhaustive=false) {
  const key = expose.path[0];
  const startup = key === "color_temp_startup";
  if (key !== "color_temp" && !startup) return;
  const viaColor=key==="color_temp" && profile.ikea_via_color===true;
  const add = (label,message,extra={}) => {
    outbound.push({...common,light:!startup,domain:"color_contract",
      color_case:label,name:`${profile.model}/${key}/${label}`,message,color_range:range,
      ...(viaColor && {ikea_via_color:true}),...extra});
  };
  const [min,max] = range;
  const middle = Math.floor((min+max)/2);
  const options = [
    ["min",min],["max",max],["below",min-25],["above",max+25],
    ["fractional",middle+0.75],["numeric-string",String(middle)],
    ["warmest","warmest"],["warm","warm"],["neutral","neutral"],
    ["cool","cool"],["coolest","coolest"],["invalid","invalid"],
  ];
  for (const initial_off of [false,true]) {
    const suffix = initial_off ? "off" : "on";
    if (exhaustive) {
      for (let value=min; value<=max; value++)
        add(`${suffix}/mired/${value}`,{[key]:value},{initial_off});
    }
    for (const [label,value] of options)
      add(`${suffix}/${label}`,{[key]:value},{initial_off});
    if (startup) {
      add(`${suffix}/previous`,{[key]:"previous"},{initial_off});
      add(`${suffix}/previous-raw`,{[key]:65535},{initial_off});
    } else {
      for (const time of [0,0.15,1.25,...(viaColor ? [6553.4] : []),6553.5,-1,6553.6])
        add(`${suffix}/transition/${time}`,{[key]:middle,transition:time},{initial_off});
      for (const percent of [0,25,100])
        add(`${suffix}/percent/${percent}`,{color_temp_percent:percent},{initial_off});
    }
  }
  if (max-min >= 4) {
    const narrowed = [min+1,max-1];
    add("dynamic-min",{[key]:"coolest"},{color_range:narrowed});
    add("dynamic-max",{[key]:"warmest"},{color_range:narrowed});
  }
}

// Check completeness from the resolved reference expose, independently of the
// generator. Report valid-domain evidence even when strict negative cases fail.
export function temperatureComplete(feature, direction, cases) {
  const key = feature.mqtt_property;
  if (!["color_temp","color_temp_startup"].includes(key) || feature.endpoint != null) return false;
  const min = feature.value_min, max = feature.value_max;
  if (!Number.isInteger(min) || !Number.isInteger(max) || min < 50 || max > 1000 || min > max) return false;
  const startup = key === "color_temp_startup";
  if (direction === "state") {
    for (const type of ["readResponse","attributeReport"]) {
      const inputs = new Set(cases.filter(t=>t.domain==="temperature_wire" && t.feature===key &&
        t.message_type===type && t.status==="matched" && t.observed_properties?.includes(key)).map(t=>t.input));
      for (let v=min;v<=max;v++) if (!inputs.has(v)) return false;
      if (startup && !inputs.has(65535)) return false;
    }
    return true;
  }
  if (direction !== "set") return false;
  const checks = new Map(cases.filter(t=>t.domain==="color_contract").map(t=>[t.color_case,t]));
  const viaColor=!startup && checks.get("on/min")?.ikea_via_color===true;
  for (const initial of ["on","off"]) {
    for (let v=min;v<=max;v++) {
      const test = checks.get(`${initial}/mired/${v}`);
      if (test?.status!=="matched" || test.message[key]!==v || test.initial_off!==(initial==="off")) return false;
      const frames=test.actual?.frames;
      const wire=frames?.[0];
      if (frames?.length!==1 || wire.endpoint!==test.endpoint || wire.cluster!==0x0300 || wire.manufacturer!==null ||
          wire.frame_type!==(startup?0:1) || wire.command!==(startup?2:viaColor?7:10)) return false;
      if (viaColor) {
        if (!test.ikea_via_color || wire.payload.length!==8 || wire.payload.slice(4).some(byte=>byte!==0)) return false;
      } else {
        const prefix=startup ? [0x10,0x40,0x21,v&255,v>>8] : [v&255,v>>8,0,0];
        if (!prefix.every((b,i)=>wire.payload[i]===b)) return false;
      }
    }
    if (viaColor) {
      const accepted=["min","max","below","above","fractional","transition/0","transition/0.15",
        "transition/1.25","transition/6553.4","percent/100"];
      if (!accepted.every(label=>checks.get(`${initial}/${label}`)?.status==="matched")) return false;
      const rejected=["invalid","numeric-string","warmest","warm","neutral","cool","coolest",
        "transition/-1","transition/6553.6","percent/0","percent/25"];
      if (!rejected.every(label=>checks.get(`${initial}/${label}`)?.status==="matched_rejection")) return false;
      continue;
    }
    const accepted = ["min","max","below","above","fractional","numeric-string","warmest","warm","neutral","cool","coolest",
      ...(startup ? ["previous","previous-raw"] : ["transition/0","transition/0.15","transition/1.25","transition/6553.5","percent/0","percent/25","percent/100"])];
    if (!accepted.every(k=>checks.get(initial+"/"+k)?.status==="matched")) return false;
    for (const k of startup ? ["invalid"] : ["invalid","transition/-1","transition/6553.6"])
      if (checks.get(initial+"/"+k)?.status!=="matched_rejection") return false;
  }
  return max-min<4 || ["dynamic-min","dynamic-max"].every(k=>checks.get(k)?.status===(viaColor ? "matched_rejection" : "matched"));
}

// These are separate wire producers. The Philips2 report returns the raw
// normalized XY pair, while ZCL reports quantize XY to four decimal places.
export function philipsColorStateComplete(feature, cases, converters, requirePhilips2=true) {
  const kind=feature.path[0];
  if (feature.endpoint != null || !["color/color_xy","color/color_hs"].includes(kind)) return false;
  const xy=kind==="color/color_xy";
  const proofs=cases.filter(test=>test.domain==="philips_color_state");
  const enhanced=!xy && proofs.some(test=>test.color_enhanced===true);
  const round=(value,scale)=>Math.round(value*scale)/scale;
  const pairs=xy
    ? [["zero",0,0],["x-max",0xfeff,0],["y-max",0,0xfeff],["x-round",32767,32768],["y-round",32768,32767],["mixed",257,64249]]
    : [["zero",0,0],["hue-max",254,0],["sat-max",0,254],["midpoint",127,127],["edge",253,1],["mixed",89,196]];
  function matches(type,label,cluster,raw) {
    const test=proofs.find(item=>item.message_type===type && item.color_case===label);
    if (test?.status!=="matched" || !isDeepStrictEqual(test.color_raw,raw) ||
        test.cluster!==(cluster==="manuSpecificPhilips2" ? 0xfc03 : 0x0300) ||
        test.actual?.color_mode!==(xy?"xy":"hs")) return false;
    const producers=test.property_producers?.[feature.mqtt_property];
    if (producers?.length!==1 || converters?.from[producers[0]]?.cluster!==cluster) return false;
    const [a,b]=raw;
    const actual=test.actual.color;
    if (xy) {
      const coordinates=cluster==="manuSpecificPhilips2" ? [a/65535,b/65535] :
        [round(a/65535,10000),round(b/65535,10000)];
      return actual?.x===coordinates[0] && actual?.y===coordinates[1];
    }
    const hue=label.startsWith("enhanced/") ? round(a*360/65535,10) : round(a*360/254,1);
    return actual?.hue===hue && actual?.saturation===round(b*100/254,1);
  }
  for (const type of ["attributeReport","readResponse"]) {
    if (!pairs.every(([label,a,b])=>matches(type,`zcl/${label}`,"lightingColorCtrl",[a,b]))) return false;
    const split=xy ? [["seed",21845,21845],["x",21000,21845],["y",21000,23500]] :
      [["seed",64,127],["hue",91,127],["sat",91,203]];
    if (!split.every(([label,a,b])=>matches(type,`${xy?"xy":"hs"}-split-${type}/${label}`,"lightingColorCtrl",[a,b]))) return false;
    if (xy && requirePhilips2 && ![["zero",0,0],["x-max",65535,0],["y-max",0,65535],["mixed",257,64249]].every(
      ([label,a,b])=>matches(type,`philips2/${label}`,"manuSpecificPhilips2",[a,b]))) return false;
    if (enhanced && ![["zero",0,0],["max",65535,254],["mixed",50000,195]].every(
      ([label,a,b])=>matches(type,`enhanced/${label}`,"lightingColorCtrl",[a,b]))) return false;
  }
  return true;
}

// A checked valid-input matrix is reported independently of strict parity.
// Keep malformed input and reserved transitions visible as strict differences.
export function philipsColorValidSetComplete(feature, cases) {
  const kind=feature.path[0];
  if (feature.endpoint != null || !["color/color_xy","color/color_hs"].includes(kind)) return false;
  const xy=kind==="color/color_xy";
  const byLabel=new Map(cases.filter(test=>test.domain==="color_contract").map(test=>[test.color_case,test]));
  const successful=xy ? [
    ["xy",[7],1.25],["rgb",[7],0.15],["rgb-array",[7],2.5],
    ["xy-min",[7],0,[0,0,0,0]],["xy-x-max",[7],6553.4,[255,255,0,0]],["xy-y-max",[7],0.15,[0,0,255,255]],
  ] : [
    ["hs",[6,0x43],1.25],["hue",[0,0x40],0.15],["saturation",[3],0],["hsv",[6,0x43],1],
    ["hs-min",[6,0x43],0],["hs-max",[6,0x43],6553.4],
  ];
  for (const [label,commands,transition,prefix] of successful) {
    const test=byLabel.get(label);
    const frames=test?.actual?.frames;
    if (test?.status!=="matched" || test.message.transition!==transition ||
        frames?.length!==(label==="hsv"?2:1)) return false;
    if (!frames.every(frame=>frame.endpoint===test.endpoint && frame.frame_type===1 && frame.manufacturer===null)) return false;
    const wire=frames.at(-1);
    const expectedTime=Math.trunc(transition*10);
    if (wire.cluster!==0x0300 || !commands.includes(wire.command) ||
        wire.payload.slice(-4).join(",")!==[expectedTime&255,expectedTime>>8,0,0].join(",")) return false;
    if (prefix && !prefix.every((byte,index)=>wire.payload[index]===byte)) return false;
    if (label==="hsv" && (frames[0].cluster!==8 || ![0,4].includes(frames[0].command))) return false;
  }
  return (xy ? ["xy-negative","xy-overflow"] : ["hs-negative","hs-overflow"]).every(label=>{
    const test=byLabel.get(label);
    return test?.status==="matched_rejection" && test.actual?.rejected===true && test.actual.frames.length===0;
  });
}
