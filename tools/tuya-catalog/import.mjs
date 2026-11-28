import { readFileSync } from "node:fs";
import { pathToFileURL } from "node:url";
import ts from "typescript";

const number = (unit, divisor = 1) => ({ type: "number", unit, divisor });
const enumeration = (wire, values) => ({
  type: "enum",
  wire,
  options: values.map((value, raw) => ({ raw, value })),
});

// The expose presets describe access and presentation. The Tuya converter below
// supplies the wire format and scaling. Extend this table when adding new presets.
const exposes = {
  "e.temperature": { key: "temperature", label: "Temperature", unit: "°C" },
  "e.humidity": { key: "humidity", label: "Humidity", unit: "%" },
  "e.illuminance": { key: "illuminance", label: "Illuminance", unit: "lx" },
  "e.presence": { key: "presence", label: "Presence", binary: true },
  "e.soil_moisture": { key: "soil_moisture", label: "Soil moisture", unit: "%" },
  "e.battery": { key: "battery", label: "Battery", unit: "%", place: "diagnostic" },
  "e.contact": { key: "contact", label: "Contact", binary: true },
  "e.switch": { key: "state", localKey: "on", label: "State", binary: true, writable: true },
  "tuya.exposes.batteryState": { key: "battery_state", label: "Battery state", place: "diagnostic" },
  "tuya.exposes.temperatureUnit": { key: "temperature_unit", label: "Temperature unit", place: "config", writable: true },
};

const converters = {
  raw: (expose) => numericExpose(expose, 1),
  divideBy10: (expose) => numericExpose(expose, 10),
  divideBy100: (expose) => numericExpose(expose, 100),
  onOff: (expose) => binaryExpose(expose, 1, 0),
  trueFalseInvert: (expose) => binaryExpose(expose, 0, 1),
  trueFalse0: (expose) => readOnlyBinary(expose, 0),
  trueFalse1: (expose) => readOnlyBinary(expose, 1),
  batteryState: (expose) => enumExpose(expose, "battery_state", "number", ["low", "medium", "high"]),
  temperatureUnit: (expose) => enumExpose(expose, "temperature_unit", "number", ["celsius", "fahrenheit"]),
  temperatureUnitEnum: (expose) => enumExpose(expose, "temperature_unit", "enum", ["celsius", "fahrenheit"]),
};

function requireThat(condition, message) {
  if (!condition) throw new Error(message);
}

function numericExpose(expose, divisor) {
  requireThat(expose.unit !== undefined, `numeric converter on ${expose.key}`);
  return { ...number(expose.unit, divisor), ...expose.limits };
}

function binaryExpose(expose, on, off) {
  requireThat(expose.binary, `binary converter on ${expose.key}`);
  return { type: "binary", wire: "bool", on, off };
}

function readOnlyBinary(expose, on) {
  requireThat(expose.binary && !expose.writable, `expected read-only binary expose ${expose.key}`);
  return { type: "binary", wire: "number", on, off: 1 - on };
}

function enumExpose(expose, key, wire, values) {
  requireThat(expose.key === key, `enum converter on ${expose.key}`);
  return enumeration(wire, values);
}

function property(object, key) {
  if (!object || !ts.isObjectLiteralExpression(object)) return undefined;
  return object.properties.find((p) => ts.isPropertyAssignment(p) && p.name.getText() === key)?.initializer;
}

function items(node, label) {
  requireThat(node && ts.isArrayLiteralExpression(node), `${label} must be a literal array`);
  return node.elements;
}

function literal(node, label) {
  requireThat(node && ts.isStringLiteral(node), `${label} must be a literal string`);
  return node.text;
}

function call(node, name) {
  return node && ts.isCallExpression(node) && node.expression.getText() === name;
}

function displayName(definition, manufacturer) {
  const labels = property(definition, "whiteLabel");
  if (labels && ts.isArrayLiteralExpression(labels)) {
    for (const label of labels.elements) {
      if (!call(label, "tuya.whitelabel")) continue;
      const fingerprints = label.arguments[3];
      if (fingerprints && ts.isArrayLiteralExpression(fingerprints)
          && fingerprints.elements.some((value) => ts.isStringLiteral(value) && value.text === manufacturer)) {
        return literal(label.arguments[1], "white-label model");
      }
    }
  }
  return literal(property(definition, "model"), "model");
}

function sharedRelayEndpoint(node) {
  requireThat(ts.isArrowFunction(node), "dynamic endpoint mapping needs review");
  let body = node.body;
  if (ts.isBlock(body)) {
    requireThat(body.statements.length === 1 && ts.isReturnStatement(body.statements[0]), "expected a literal endpoint map");
    body = body.statements[0].expression;
  }
  if (body && ts.isParenthesizedExpression(body)) body = body.expression;
  requireThat(body && ts.isObjectLiteralExpression(body), "expected a literal endpoint map");
  const channels = new Map();
  for (const field of body.properties) {
    requireThat(ts.isPropertyAssignment(field) && ts.isIdentifier(field.name) && ts.isNumericLiteral(field.initializer),
      "expected literal relay channels and endpoints");
    const channel = field.name.text;
    const endpoint = Number(field.initializer.text);
    requireThat(/^l[1-4]$/.test(channel) && !channels.has(channel) && Number.isInteger(endpoint) && endpoint >= 1 && endpoint <= 240,
      `unsupported relay endpoint ${channel}`);
    channels.set(channel, endpoint);
  }
  const endpoints = new Set(channels.values());
  requireThat(channels.size >= 2 && endpoints.size === 1, "expected two to four relays sharing one Tuya endpoint");
  return { channels, endpoint: endpoints.values().next().value };
}

function relayExpose(node, channels) {
  if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) && node.expression.name.text === "setAccess") {
    const [key, access] = node.arguments;
    requireThat(node.arguments.length === 2 && literal(key, "relay access property") === "state"
      && access.getText() === "ea.STATE_SET", "unsupported relay access");
    node = node.expression.expression;
  }
  requireThat(ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)
    && node.expression.name.text === "withEndpoint" && node.arguments.length === 1, "expected a switch with a literal endpoint");
  const channel = literal(node.arguments[0], "relay channel");
  const factory = node.expression.expression;
  requireThat((call(factory, "e.switch") || call(factory, "tuya.exposes.switch")) && factory.arguments.length === 0
    && channels.has(channel), `unsupported relay expose ${channel}`);
  return { key: `state_${channel}`, label: `Relay ${channel.slice(1)}`, binary: true, writable: true };
}

function standaloneExpose(node) {
  const methods = new Map();
  while (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
    const name = node.expression.name.text;
    if (!name.startsWith("with")) break;
    requireThat(node.arguments.length === 1 && !methods.has(name), `unsupported expose option ${name}`);
    methods.set(name, node.arguments[0]);
    node = node.expression.expression;
  }
  requireThat(ts.isCallExpression(node), `unsupported expose ${node.getText()}`);
  const name = node.expression.getText().replace(/\s/g, "");
  const description = methods.has("withDescription") ? literal(methods.get("withDescription"), "description") : undefined;
  methods.delete("withDescription");
  if (Object.hasOwn(exposes, name)) {
    requireThat(node.arguments.length === 0 && methods.size === 0, `unsupported expose ${name}`);
    return { ...exposes[name], description };
  }
  requireThat(name === "e.numeric" || name === "e.binary", `unsupported expose ${name}`);
  const [propertyName, access, on, off] = node.arguments;
  const key = literal(propertyName, "feature name");
  requireThat(/^[a-z][a-z0-9_]*$/.test(key), `invalid feature name ${key}`);
  const mode = access?.getText();
  requireThat(mode === "ea.STATE" || mode === "ea.STATE_SET", `unsupported access for ${key}`);
  const writable = mode === "ea.STATE_SET";
  const label = key.replaceAll("_", " ").replace(/^./, (initial) => initial.toUpperCase());
  const feature = { key, label, description, writable, place: writable ? "config" : "card" };
  if (name === "e.binary") {
    requireThat(node.arguments.length === 4 && literal(on, "on value") === "ON"
      && literal(off, "off value") === "OFF" && methods.size === 0, `unsupported binary expose ${key}`);
    return { ...feature, binary: true, mqttOnOff: true };
  }
  requireThat(node.arguments.length === 2, `unsupported numeric expose ${key}`);
  const limitNames = { withValueMin: "min", withValueMax: "max", withValueStep: "step" };
  const limits = {};
  let unit = "";
  for (const [method, argument] of methods) {
    if (method === "withUnit") {
      unit = literal(argument, "unit").replace("℃", "°C");
      continue;
    }
    const text = argument.getText();
    requireThat(Object.hasOwn(limitNames, method) && /^-?\d+(\.\d+)?$/.test(text), `unsupported numeric option ${method}`);
    limits[limitNames[method]] = Number(text);
  }
  requireThat(!writable || (Number.isFinite(limits.min) && Number.isFinite(limits.max)
    && limits.min <= limits.max && limits.step > 0), `missing or invalid numeric bounds for ${key}`);
  return { ...feature, unit, limits };
}

function convert(definition, manufacturer, zigbeeModel) {
  const allowed = new Set(["fingerprint", "model", "vendor", "description", "whiteLabel", "extend", "exposes", "meta", "ota", "endpoint"]);
  for (const entry of definition.properties) {
    const key = entry.name?.getText();
    requireThat(ts.isPropertyAssignment(entry) && allowed.delete(key), `unsupported or duplicate definition field ${key}`);
  }
  const endpointMap = property(definition, "endpoint");
  const relays = endpointMap ? sharedRelayEndpoint(endpointMap) : null;
  const extensions = items(property(definition, "extend"), "extend");
  requireThat(extensions.length === 1 && call(extensions[0], "tuya.modernExtend.tuyaBase"), "unsupported extension");
  const config = extensions[0].arguments[0];
  requireThat(property(config, "dp")?.kind === ts.SyntaxKind.TrueKeyword, "expected tuyaBase({dp: true})");
  for (const arg of config.properties) {
    const name = arg.name?.getText();
    requireThat(ts.isPropertyAssignment(arg) && (
      (["dp", "queryOnConfigure", "queryOnDeviceAnnounce"].includes(name) && arg.initializer.kind === ts.SyntaxKind.TrueKeyword)
      || (name === "timeStart" && ts.isStringLiteral(arg.initializer) && ["1970", "2000"].includes(arg.initializer.text))
    ), `unsupported Tuya setup option ${name}`);
  }
  const meta = property(definition, "meta");
  const dpRows = items(property(meta, "tuyaDatapoints"), "tuyaDatapoints");
  requireThat(relays
    ? meta.properties.length === 2 && property(meta, "multiEndpoint")?.kind === ts.SyntaxKind.TrueKeyword
    : meta.properties.length === 1, "additional converter metadata needs review");
  const datapoints = new Map();
  const ids = new Set();
  for (const row of dpRows) {
    const [id, name, converter, ...extra] = items(row, "datapoint");
    const key = literal(name, "datapoint name");
    requireThat(id && ts.isNumericLiteral(id) && converter && extra.length === 0, `unsupported datapoint ${key}`);
    const dp = Number(id.text);
    requireThat(Number.isInteger(dp) && dp >= 0 && dp <= 255 && !ids.has(dp) && !datapoints.has(key), `invalid or duplicate datapoint ${key}`);
    ids.add(dp);
    datapoints.set(key, { dp, converter: converter.getText() });
  }
  const features = items(property(definition, "exposes"), "exposes").map((node) => {
    const expose = relays ? relayExpose(node, relays.channels) : standaloneExpose(node);
    const dp = datapoints.get(expose.key);
    requireThat(dp, `missing datapoint for ${expose.key}`);
    datapoints.delete(expose.key);
    const prefix = "tuya.valueConverter.";
    const converter = dp.converter.slice(prefix.length);
    requireThat(dp.converter.startsWith(prefix) && Object.hasOwn(converters, converter), `unsupported conversion ${dp.converter}`);
    return {
      key: expose.localKey ?? expose.key,
      label: expose.label,
      dp: dp.dp,
      place: expose.place ?? "card",
      ...(expose.writable ? { writable: true } : {}),
      ...(expose.description !== undefined ? { description: expose.description } : {}),
      ...(expose.mqttOnOff ? { mqtt_on_off: true } : {}),
      kind: converters[converter](expose),
    };
  });
  requireThat(datapoints.size === 0, `unhandled datapoints: ${[...datapoints.keys()].join(", ")}`);
  requireThat(!relays || features.length === relays.channels.size, "missing relay expose");
  return {
    model: zigbeeModel,
    manufacturer,
    name: displayName(definition, manufacturer),
    description: literal(property(definition, "description"), "description"),
    card: relays || features.some((feature) => feature.key === "on") ? "outlet" : "sensor",
    ...(relays ? { tuya_endpoint: relays.endpoint } : {}),
    ...(property(config, "timeStart")?.text === "1970" ? { tuya_time_since_2000: false } : {}),
    ...(property(config, "queryOnDeviceAnnounce")?.kind === ts.SyntaxKind.TrueKeyword ? { query_on_announce: true } : {}),
    features,
  };
}

function sourceIndex(source) {
  const parsed = ts.createSourceFile("tuya.ts", source, ts.ScriptTarget.Latest, true, ts.ScriptKind.TS);
  requireThat(parsed.parseDiagnostics.length === 0, "invalid upstream TypeScript");
  const matches = new Map();
  let otherDefinitions = 0;
  function visit(node) {
    const fingerprint = property(node, "fingerprint");
    if (property(node, "model") && (fingerprint || property(node, "zigbeeModel"))) {
      let indexed = false;
      if (call(fingerprint, "tuya.fingerprint")) {
        const [model, manufacturers] = fingerprint.arguments;
        if (model && manufacturers && ts.isStringLiteral(model) && ts.isArrayLiteralExpression(manufacturers)
            && manufacturers.elements.every(ts.isStringLiteral)) {
          for (const id of manufacturers.elements) {
            const candidates = matches.get(id.text) ?? [];
            candidates.push([node, model.text]);
            matches.set(id.text, candidates);
            indexed = true;
          }
        }
      }
      if (!indexed) otherDefinitions++;
    }
    ts.forEachChild(node, visit);
  }
  visit(parsed);
  return { matches, otherDefinitions };
}

export function inventory(source, base) {
  requireThat(base.version === 1 && Array.isArray(base.profiles), "invalid base catalog");
  const { matches, otherDefinitions } = sourceIndex(source);
  const manufacturers = [];
  for (const [manufacturer, candidates] of matches) {
    if (candidates.length !== 1) {
      manufacturers.push({ manufacturer, status: "review", reason: `ambiguous fingerprint (${candidates.length} definitions)` });
      continue;
    }
    const [[definition, model]] = candidates;
    const existing = base.profiles.find((profile) => profile.model === model && profile.manufacturer === manufacturer);
    if (existing) {
      manufacturers.push({ manufacturer, model, name: existing.name, status: "existing" });
      continue;
    }
    try {
      const profile = convert(definition, manufacturer, model);
      manufacturers.push({
        manufacturer, model, name: profile.name, status: "importable",
        features: profile.features.map(({ key, dp, writable }) => ({ key, dp, writable: !!writable })),
      });
    } catch (error) {
      const display = property(definition, "model");
      const fields = property(definition, "exposes");
      const recognized = fields && ts.isArrayLiteralExpression(fields)
        ? fields.elements.filter(ts.isCallExpression).map((node) => exposes[node.expression.getText()]?.key).filter(Boolean)
        : [];
      manufacturers.push({
        manufacturer, model, name: display && ts.isStringLiteral(display) ? display.text : undefined,
        status: "review", recognized_exposes: recognized, reason: error.message,
      });
    }
  }
  const counts = { existing: 0, importable: 0, review: 0, definitions_without_literal_fingerprint: otherDefinitions };
  for (const row of manufacturers) counts[row.status]++;
  return { counts, manufacturers };
}

export function importProfiles(source, base, manufacturerIds) {
  requireThat(base.version === 1 && Array.isArray(base.profiles), "invalid base catalog");
  requireThat(Array.isArray(manufacturerIds) && manufacturerIds.length > 0
    && manufacturerIds.every((id) => typeof id === "string") && new Set(manufacturerIds).size === manufacturerIds.length,
  "select distinct manufacturer IDs");
  const { matches } = sourceIndex(source);
  const merged = [...base.profiles];
  for (const manufacturer of manufacturerIds) {
    const candidates = matches.get(manufacturer) ?? [];
    requireThat(candidates.length === 1, `${manufacturer}: expected one literal fingerprint, found ${candidates.length}`);
    const [[definition, model]] = candidates;
    requireThat(!merged.some((profile) => profile.model === model && profile.manufacturer === manufacturer),
      `${manufacturer}: would overwrite an existing profile`);
    try {
      merged.push(convert(definition, manufacturer, model));
    } catch (error) {
      throw new Error(`${manufacturer}: ${error.message}`, { cause: error });
    }
  }
  return { version: 1, profiles: merged };
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const args = process.argv.slice(2);
    if (args[0] === "--inventory") {
      const [, sourcePath, basePath] = args;
      requireThat(sourcePath && basePath, "usage: node import.mjs --inventory <tuya.ts> <base.json>");
      process.stdout.write(JSON.stringify(inventory(readFileSync(sourcePath, "utf8"),
        JSON.parse(readFileSync(basePath, "utf8"))), null, 2) + "\n");
    } else {
      const [sourcePath, basePath, selectionPath] = args;
      requireThat(sourcePath && basePath && selectionPath, "usage: node import.mjs <tuya.ts> <base.json> <selection.json>");
      const selection = JSON.parse(readFileSync(selectionPath, "utf8"));
      const base = JSON.parse(readFileSync(basePath, "utf8"));
      const catalog = importProfiles(readFileSync(sourcePath, "utf8"), base, selection.manufacturer_ids);
      process.stdout.write(JSON.stringify(catalog, null, 2) + "\n");
    }
  } catch (error) {
    process.stderr.write(`Tuya import failed: ${error.message}\n`);
    process.exitCode = 1;
  }
}
