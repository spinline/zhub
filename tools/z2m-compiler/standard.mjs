import { ts } from "../tuya-catalog/import.mjs";

export function property(node, key) {
  if (!node || !ts.isObjectLiteralExpression(node)) return undefined;
  return node.properties.find(p => ts.isPropertyAssignment(p) && (p.name.text ?? p.name.getText()) === key)?.initializer;
}

export function literal(node) {
  if (node && ts.isStringLiteral(node)) return node.text;
  if (node && ts.isNumericLiteral(node)) return Number(node.text);
  if (node?.kind === ts.SyntaxKind.TrueKeyword) return true;
  if (node?.kind === ts.SyntaxKind.FalseKeyword) return false;
  if (node && ts.isPrefixUnaryExpression(node) && node.operator === ts.SyntaxKind.MinusToken && ts.isNumericLiteral(node.operand))
    return -Number(node.operand.text);
  if (node && ts.isParenthesizedExpression(node)) return literal(node.expression);
  if (node && ts.isAsExpression(node) && node.type.getText() === "const") return literal(node.expression);
  if (node && ts.isArrayLiteralExpression(node)) return node.elements.flatMap(item => {
    if (!ts.isSpreadElement(item)) return [literal(item)];
    const values = literal(item.expression);
    check(Array.isArray(values), "non-array literal spread");
    return values;
  });
  if (node && ts.isObjectLiteralExpression(node)) {
    const pairs = node.properties.flatMap(p => {
      if (ts.isSpreadAssignment(p)) {
        const attributes = literal(p.expression);
        check(attributes && typeof attributes === "object" && !Array.isArray(attributes), "non-object literal spread");
        return Object.entries(attributes);
      }
      check(ts.isPropertyAssignment(p) && (ts.isIdentifier(p.name) || ts.isStringLiteral(p.name)), "dynamic option");
      return [[p.name.text, literal(p.initializer)]];
    });
    check(new Set(pairs.map(([key]) => key)).size === pairs.length, "duplicate option");
    return Object.fromEntries(pairs);
  }
  throw new Error(`unsupported expression ${node?.getText().slice(0, 80)}`);
}

function check(ok, reason) {
  if (!ok) throw new Error(reason);
}

const clusters = {
  msTemperatureMeasurement: [0x0402, { measuredValue: [0, 0x29] }],
  msRelativeHumidity: [0x0405, { measuredValue: [0, 0x21] }],
  msPressureMeasurement: [0x0403, { measuredValue: [0, 0x29] }],
  msSoilMoisture: [0x0408, { measuredValue: [0, 0x21] }],
  genPowerCfg: [1, { batteryVoltage: [0x20, 0x20], batteryPercentageRemaining: [0x21, 0x20] }],
  genOnOff: [6, { onOff: [0, 0x10], startUpOnOff: [0x4003, 0x30] }],
  hvacThermostat: [0x0201, { localTemp: [0, 0x29], occupiedHeatingSetpoint: [0x12, 0x29], systemMode: [0x1c, 0x30] }],
};
const measurementReport = { min: 10, max: 3600, change: 100 };
const presets = {
  temperature: { name: "temperature", cluster: "msTemperatureMeasurement", attribute: "measuredValue", description: "Measured temperature value", unit: "°C", scale: 100, reporting: measurementReport },
  humidity: { name: "humidity", cluster: "msRelativeHumidity", attribute: "measuredValue", description: "Measured relative humidity", unit: "%", scale: 100, reporting: measurementReport },
  pressure: { name: "pressure", cluster: "msPressureMeasurement", attribute: "measuredValue", description: "The measured atmospheric pressure", unit: "hPa", reporting: { ...measurementReport, change: 5 } },
  soilMoisture: { name: "soil_moisture", cluster: "msSoilMoisture", attribute: "measuredValue", description: "Measured soil moisture value", unit: "%", scale: 100, reporting: measurementReport },
};
const reportTimes = {
  MIN: 0, MAX: 65000, "1_SECOND": 1, "5_SECONDS": 5, "10_SECONDS": 10,
  "1_MINUTE": 60, "2_MINUTES": 120, "5_MINUTES": 300, "30_MINUTES": 1800,
  "1_HOUR": 3600, "4_HOURS": 14400,
};

function reporting(report) {
  if (!report) return undefined;
  const seconds = value => typeof value === "number" ? value : reportTimes[value];
  const min = seconds(report.min), max = seconds(report.max);
  check(Number.isInteger(min) && Number.isInteger(max) && min >= 0 && max >= min &&
    max <= 65535 && Number.isSafeInteger(report.change) && report.change >= 0 &&
    Object.keys(report).every(key => ["min", "max", "change"].includes(key)), "unsupported reporting parameters");
  return { min, max, change: report.change };
}

function batteryFeatures(args) {
  const accepted = ["percentage", "voltage", "percentageReporting", "voltageReporting", "dontDividePercentage",
    "percentageReportingConfig", "voltageReportingConfig"];
  check(args && Object.keys(args).every(key => accepted.includes(key)), "unsupported battery converter option");
  const { percentage = true, voltage = false, percentageReporting = true, voltageReporting = false,
    dontDividePercentage = false, percentageReportingConfig = {min:"1_HOUR",max:"MAX",change:10},
    voltageReportingConfig = {min:"1_HOUR",max:"MAX",change:10} } = args;
  check([percentage, voltage, percentageReporting, voltageReporting, dontDividePercentage].every(v => typeof v === "boolean"),
    "nonliteral battery flag");
  check((percentage || !percentageReporting) && (voltage || !voltageReporting), "reporting for an unexposed battery feature");
  const fields = [];
  if (percentage) fields.push({
    key: "battery", label: "Battery", description: "Remaining battery in %", place: "diagnostic",
    kind: {type: "number", unit: "%", divisor: dontDividePercentage ? 1 : 2, invalid: 255, min: 0, max: 100},
    zcl: {cluster: 1, attribute: 33, data_type: 32, report: percentageReporting ? reporting(percentageReportingConfig) : undefined},
  });
  if (voltage) fields.push({
    key: "voltage", label: "Voltage", description: "Reported battery voltage in millivolts", place: "diagnostic",
    kind: {type: "number", unit: "mV", divisor: 0.01, invalid: 255},
    zcl: {cluster: 1, attribute: 32, data_type: 32, report: voltageReporting ? reporting(voltageReportingConfig) : undefined},
  });
  return fields;
}

function switchFeatures(args) {
  check(args && Object.keys(args).every(key => ["powerOnBehavior", "configureReporting", "description"].includes(key)),
    "unsupported onOff option");
  const {powerOnBehavior = true, configureReporting = true, description = "On/off state of this switch"} = args;
  check(typeof powerOnBehavior === "boolean" && typeof configureReporting === "boolean" && typeof description === "string",
    "invalid onOff option");
  return {type:"on_off", power_on_behavior:powerOnBehavior, description,
    report:configureReporting ? {min:0,max:65000,change:1} : undefined};
}

function occupancyFeatures(args) {
  check(args && Object.keys(args).every(key => ["reporting", "reportingConfig"].includes(key)), "unsupported occupancy option");
  const {reporting: enabled = true, reportingConfig = {min:"MIN",max:"1_HOUR",change:0}} = args;
  check(typeof enabled === "boolean", "invalid occupancy reporting flag");
  return {type:"occupancy", report:enabled ? reporting(reportingConfig) : undefined};
}

function illuminanceFeatures(args) {
  check(args && Object.keys(args).every(key => ["reporting"].includes(key)), "unsupported illuminance option");
  const {reporting: report = {min:"10_SECONDS",max:"1_HOUR",change:5}} = args;
  return {type:"illuminance", report:reporting(report)};
}

function lightExtend(args) {
  const keys = ["effect", "brightness", "powerOnBehavior", "colorTemp", "configureReporting", "levelReportingConfig", "turnsOffAtBrightness1"];
  check(args && Object.keys(args).every(key => keys.includes(key)), "unsupported light option");
  const {effect = true, brightness = true, powerOnBehavior = true, configureReporting = false,
    colorTemp, levelReportingConfig, turnsOffAtBrightness1 = false} = args;
  check([effect, brightness, powerOnBehavior, configureReporting, turnsOffAtBrightness1].every(value => typeof value === "boolean"), "invalid light flags");
  const result = {type:"light", brightness, effect, power_on_behavior:powerOnBehavior, ...(turnsOffAtBrightness1 && {minimum_brightness:2})};
  if (configureReporting) {
    result.on_off_report = {min:0,max:65000,change:1};
    if (brightness) result.brightness_report = reporting({min:5,max:65000,change:1,...levelReportingConfig});
  }
  if (colorTemp !== undefined) {
    check(colorTemp && Object.keys(colorTemp).every(key => ["range","startup"].includes(key))
      && (colorTemp.startup === undefined || typeof colorTemp.startup === "boolean") && Array.isArray(colorTemp.range) && colorTemp.range.length === 2,
      "light color temperature needs a literal bounded range");
    const [min,max] = colorTemp.range;
    check(Number.isInteger(min) && Number.isInteger(max) && min > 0 && min <= max && max <= 0xfeff,
      "invalid color temperature range");
    result.color_temp = {min,max,startup:colorTemp.startup ?? true,report:configureReporting ? {min:10,max:65000,change:1} : undefined};
  }
  return result;
}

function extensionItems(node, active = new Set()) {
  check(node && ts.isArrayLiteralExpression(node), "unsupported Modern Extend list");
  check(!active.has(node), "cyclic Modern Extend list");
  active.add(node);
  const items = node.elements.flatMap(item => ts.isSpreadElement(item)
    ? extensionItems(item.expression, active) : [item]);
  active.delete(node);
  return items;
}

export function standardProfile(definition, aliases) {
  const extensions = property(definition, "extend");
  const allowed = new Set(["model", "vendor", "description", "fingerprint", "zigbeeModel", "extend"]);
  check(definition.properties.every(p => ts.isPropertyAssignment(p) && allowed.delete(p.name.text)), "custom definition field needs native review");
  check(extensions && ts.isArrayLiteralExpression(extensions) && extensions.elements.length, "missing literal Modern Extend list");
  let identify = false, card = "sensor";
  const native = [];
  const features = extensionItems(extensions).flatMap(extension => {
    check(ts.isCallExpression(extension) && extension.arguments.length <= 1, "unsupported Modern Extend expression");
    const {expression} = extension;
    const extensionName = ts.isPropertyAccessExpression(expression) && aliases.get(expression.expression.getText()) === "*"
      ? expression.name.text : ts.isIdentifier(expression) ? aliases.get(expression.text) : undefined;
    check(extensionName && extensionName !== "*", "unsupported Modern Extend expression");
    const input = extension.arguments.length ? literal(extension.arguments[0]) : {};
    if (extensionName === "battery") return batteryFeatures(input);
    if (extensionName === "onOff") {
      card = "outlet";
      native.push(switchFeatures(input));
      return [];
    }
    if (extensionName === "light") {
      card = "light";
      native.push(lightExtend(input));
      return [];
    }
    if (extensionName === "occupancy" || extensionName === "illuminance") {
      native.push(extensionName === "occupancy" ? occupancyFeatures(input) : illuminanceFeatures(input));
      return [];
    }
    if (extensionName === "identify") {
      check(!identify && Object.keys(input).every(key => key === "isSleepy") &&
        (input.isSleepy === undefined || input.isSleepy === false), "unsupported identify option");
      identify = true;
      native.push({type:"identify"});
      return [];
    }
    const preset = Object.hasOwn(presets, extensionName) ? presets[extensionName] : null;
    check(preset || ["numeric", "binary", "enumLookup"].includes(extensionName), `unsupported Modern Extend ${extensionName}`);
    const args = { ...(preset && { access: "STATE_GET", ...preset }), ...input };
    const allowed = new Set(["name", "label", "description", "cluster", "attribute", "unit", "scale", "access", "reporting", "valueMin", "valueMax", "valueStep", "entityCategory", "valueOn", "valueOff", "lookup"]);
    check(args && Object.keys(input).every(key => allowed.has(key)), "unsupported attribute option");
    const cluster = clusters[args.cluster];
    const attribute = cluster?.[1][args.attribute];
    check(cluster && attribute && typeof args.name === "string" && typeof args.description === "string", "unknown standard ZCL attribute");
    const access = args.access ?? "ALL";
    check(["STATE", "STATE_GET", "STATE_SET", "ALL"].includes(access), "unsupported access flags");
    const writable = ["STATE_SET", "ALL"].includes(access);
    const zcl = { cluster: cluster[0], attribute: attribute[0], data_type: attribute[1], report: reporting(args.reporting) };
    const place = args.entityCategory ?? (writable ? "config" : "card");
    check(["card", "config", "diagnostic"].includes(place), "unsupported entity category");
    let kind;
    if (extensionName === "enumLookup") {
      check(args.lookup && Object.values(args.lookup).every(value => Number.isInteger(value) && value >= 0 && value <= 255), "unsupported enum lookup");
      kind = { type: "enum", options: Object.entries(args.lookup).map(([value, raw]) => ({ raw, value })) };
    } else if (extensionName === "binary") {
      check(args.valueOn?.[0] === true && args.valueOff?.[0] === false &&
        args.valueOn?.[1] === 1 && args.valueOff?.[1] === 0, "unsupported binary MQTT values");
      kind = { type: "binary", on: 1, off: 0 };
    } else {
      check(Number.isFinite(args.scale ?? 1) && (args.scale ?? 1) > 0, "unsupported scale");
      kind = { type: "number", unit: args.unit ?? "", divisor: args.scale ?? 1,
        min: args.valueMin, max: args.valueMax, step: args.valueStep };
    }
    return { key: args.name, label: args.label ?? args.name, description: args.description, place, writable, kind, zcl };
  });
  check((features.length || native.length) && new Set(features.map(feature => feature.key)).size === features.length,
    "missing or duplicate feature names");
  return {card, features, ...(native.length && {extends:native})};
}
