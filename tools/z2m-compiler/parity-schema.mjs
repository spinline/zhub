import { isDeepStrictEqual } from "node:util";

// Only aliases already implemented in Zhub's MQTT state and command paths.
const aliases = {on:"state", level:"brightness", setpoint:"current_heating_setpoint"};
const constraints = ["value_min","value_max","value_step","length_min","length_max","unit",
  "value_on","value_off","value_toggle","values","presets"];
const transparentGroups = new Set(["light","switch","climate","cover","lock","fan"]);

function semantics(node) {
  const fields = {type:node.type, access:node.access ?? null};
  for (const key of constraints) {
    if (node[key] === undefined) continue;
    if (key === "unit") fields.unit = ({"mireds":"mired","℃":"°C","℉":"°F"})[node.unit] ?? node.unit;
    else if (key === "values") fields.values = [...node.values].sort();
    else if (key === "presets") fields.presets = node.presets.map(({name,value})=>({name,value}))
      .sort((a,b)=>a.name.localeCompare(b.name));
    else fields[key] = node[key];
  }
  return fields;
}

export function normalizeExposes(exposes, endpointMap = {}, source = "zigbee2mqtt") {
  const features = new Map(), duplicates = [], platform = [];
  const byId = new Map(Object.entries(endpointMap).map(([name,id])=>[String(id),name]));
  function visit(node, parents, inherited, listItem = false) {
    const declared = node.endpoint === undefined ? inherited : String(node.endpoint);
    const explicit = byId.get(declared) ?? declared;
    let property = listItem ? "[]" : node.property ?? node.name;
    if (!property && transparentGroups.has(node.type) && Array.isArray(node.features)) {
      for (const child of node.features) visit(child, parents, explicit);
      return;
    }
    // Lists carry an item schema even when that item has no MQTT property.
    if (!property) property = "<unnamed:" + node.type + ">";
    let endpoint = explicit;
    if (!listItem && !parents.length && endpoint === undefined) {
      const suffix = Object.keys(endpointMap).sort((a,b)=>b.length-a.length).find(name=>property.endsWith("_"+name));
      if (suffix) endpoint = suffix;
    }
    if (!listItem && endpoint && property.endsWith("_"+endpoint)) property = property.slice(0,-endpoint.length-1);
    if (source === "zhub" && !parents.length && Object.hasOwn(aliases,property)) property = aliases[property];
    // XY and HS share the MQTT property color, but describe different object shapes.
    if (property === "color" && ["color_xy","color_hs"].includes(node.name)) property += "/" + node.name;
    const path = [...parents, property];
    const key = JSON.stringify([endpoint ?? null, ...path]);
    const normalized = {path, endpoint:endpoint ?? null, endpoint_id:endpoint === undefined ? null : endpointMap[endpoint] ?? null,
      mqtt_property:node.property ?? node.name ?? null, ...semantics(node)};
    if (!parents.length && property === "linkquality") {
      platform.push(normalized);
      return;
    }
    if (features.has(key)) duplicates.push(normalized);
    else features.set(key, normalized);
    for (const child of node.features ?? []) visit(child, path, endpoint);
    if (node.item_type) visit(node.item_type, path, endpoint, true);
  }
  for (const root of exposes) visit(root, [], undefined);
  return {features, duplicates, platform};
}

export function compareExposes(reference, native) {
  const matching = [], missing = [], different = [], additional = [];
  for (const [id, expected] of reference.features) {
    const actual = native.features.get(id);
    if (!actual) {
      missing.push({id, expected});
      continue;
    }
    const differences = [];
    for (const field of ["type","access", "endpoint_id", ...constraints]) {
      if (!isDeepStrictEqual(expected[field], actual[field]))
        differences.push({field, expected:expected[field] ?? null, actual:actual[field] ?? null});
    }
    if (differences.length) different.push({id, expected, actual, differences});
    else matching.push({id, feature:expected});
  }
  for (const [id, feature] of native.features)
    if (!reference.features.has(id)) additional.push({id, feature});
  const total = reference.features.size + reference.duplicates.length;
  return {total, matching, missing, different, additional,
    duplicates:{zigbee2mqtt:reference.duplicates, zhub:native.duplicates},
    platform:{zigbee2mqtt:reference.platform,zhub:native.platform},
    percentage:total ? Math.round(10000*matching.length/total)/100 : null};
}
