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

export function addStandardColorWrites(outbound, common, expose, profile, range) {
  const key = expose.path[0];
  const startup = key === "color_temp_startup";
  if (key !== "color_temp" && !startup) return;
  const add = (label,message,extra={}) => {
    outbound.push({...common,light:!startup,domain:"color_contract",
      name:`${profile.model}/${key}/${label}`,message,color_range:range,...extra});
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
    for (const [label,value] of options)
      add(`${suffix}/${label}`,{[key]:value},{initial_off});
    if (startup) {
      add(`${suffix}/previous`,{[key]:"previous"},{initial_off});
      add(`${suffix}/previous-raw`,{[key]:65535},{initial_off});
    } else {
      for (const time of [0,0.15,1.25,6553.5,-1,6553.6])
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
