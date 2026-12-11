import { ts } from "../tuya-catalog/import.mjs";
import { staticResolver } from "./static.mjs";

export function property(node, key) {
  if (!node || !ts.isObjectLiteralExpression(node)) return undefined;
  return node.properties.find(p => ts.isPropertyAssignment(p) && (p.name.text ?? p.name.getText()) === key)?.initializer;
}

export const literal = node => staticResolver().value(node);

function check(ok, reason) {
  if (!ok) throw new Error(reason);
}

const clusters = {
  msCO2: [0x040d, { measuredValue: [0, 0x39] }],
  genAnalogInput: [0x000c, {}],
  msIlluminanceMeasurement: [0x0400, { measuredValue: [0, 0x21] }],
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
  co2: { name: "co2", label: "CO2", cluster: "msCO2", attribute: "measuredValue", description: "Measured value",
    unit: "ppm", scale: 0.000001, reporting: { min: 10, max: 3600, change: 0.00005 } },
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

function reporting(report, float = false) {
  if (!report) return undefined;
  const seconds = value => typeof value === "number" ? value : reportTimes[value];
  const min = seconds(report.min), max = seconds(report.max);
  check(Number.isInteger(min) && Number.isInteger(max) && min >= 0 && max >= min &&
    max <= 65535 && (float ? Number.isFinite(Math.fround(report.change)) : Number.isSafeInteger(report.change)) &&
    typeof report.change === "number" && report.change >= 0 &&
    Object.keys(report).every(key => ["min", "max", "change"].includes(key)), "unsupported reporting parameters");
  let change = report.change;
  if (float) {
    const bytes = Buffer.alloc(4);
    bytes.writeFloatLE(change);
    change = bytes.readUInt32LE();
  }
  return { min, max, change };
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

function switchFeatures(args, endpoints) {
  check(args && Object.keys(args).every(key => ["powerOnBehavior", "configureReporting", "description", "endpointNames"].includes(key)),
    "unsupported onOff option");
  const {powerOnBehavior = true, configureReporting = true, description = "On/off state of this switch"} = args;
  check(typeof powerOnBehavior === "boolean" && typeof configureReporting === "boolean" && typeof description === "string",
    "invalid onOff option");
  const settings = {power_on_behavior:powerOnBehavior, description,
    report:configureReporting ? {min:0,max:65000,change:1} : undefined};
  if (!endpoints) {
    check(args.endpointNames === undefined, "relay endpoint names require a map");
    return {type:"on_off", ...settings};
  }
  const names = args.endpointNames;
  check(Array.isArray(names) && names.length > 0 && new Set(names).size === names.length &&
    names.every(name => typeof name === "string" && name.length <= 24 && Object.hasOwn(endpoints,name)),
    "multi-channel relay needs known endpoint names");
  return {type:"relay_bank", endpoints:Object.fromEntries(names.map(name=>[name,endpoints[name]])), ...settings};
}

function onOffRemote(args, endpoints) {
  const {commands=["on","off","toggle"],bind=true,endpointNames} = args;
  check(Object.keys(args).every(key=>["commands","bind","endpointNames"].includes(key)) &&
    typeof bind === "boolean" && Array.isArray(commands) && commands.length &&
    new Set(commands).size === commands.length && commands.every(command=>["on","off","toggle"].includes(command)),
    "invalid remote commands");
  let mapping;
  if (endpoints) {
    check(Array.isArray(endpointNames) && endpointNames.length && new Set(endpointNames).size === endpointNames.length &&
      endpointNames.length === Object.keys(endpoints).length &&
      endpointNames.every(name=>typeof name === "string" && name.length <= 24 && Object.hasOwn(endpoints,name)),
      "remote needs matching named endpoint map");
    mapping = Object.fromEntries(endpointNames.map(name=>[name,endpoints[name]]));
  } else {
    check(endpointNames === undefined, "remote endpoint names require a map");
  }
  return {type:"remote_on_off",commands,bind,endpoints:mapping};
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
  const keys = ["effect", "brightness", "powerOnBehavior", "colorTemp", "configureReporting", "levelReportingConfig", "turnsOffAtBrightness1", "color"];
  check(args && Object.keys(args).every(key => keys.includes(key)), "unsupported light option");
  const {effect = true, brightness = true, powerOnBehavior = true, configureReporting = false,
    colorTemp, color, levelReportingConfig, turnsOffAtBrightness1 = false} = args;
  check([effect, brightness, powerOnBehavior, configureReporting, turnsOffAtBrightness1].every(value => typeof value === "boolean"), "invalid light flags");
  const result = {type:"light", brightness, effect, power_on_behavior:powerOnBehavior, ...(turnsOffAtBrightness1 && {minimum_brightness:2})};
  if (configureReporting) {
    result.on_off_report = {min:0,max:65000,change:1};
    if (brightness) result.brightness_report = reporting({min:5,max:65000,change:1,...levelReportingConfig});
  }
  if (color !== undefined && color !== false) {
    const options = color === true ? {} : color;
    check(options && typeof options === "object" && !Array.isArray(options) &&
      Object.keys(options).every(key=>["modes","applyRedFix","enhancedHue"].includes(key)), "unsupported color option");
    const {modes=["xy"],applyRedFix=false,enhancedHue=false}=options;
    check(Array.isArray(modes) && modes.includes("xy") && new Set(modes).size === modes.length &&
      modes.every(mode=>["xy","hs"].includes(mode)) && typeof applyRedFix === "boolean" && typeof enhancedHue === "boolean" &&
      (!enhancedHue || modes.includes("hs")),"unsupported light color modes");
    result.color = {xy:true,hs:modes.includes("hs"),enhanced_hue:enhancedHue,apply_red_fix:applyRedFix};
    if (configureReporting) result.color_report={min:10,max:65000,change:1};
  }
  if (colorTemp !== undefined) {
    check(colorTemp && typeof colorTemp === "object" && !Array.isArray(colorTemp) &&
      Object.keys(colorTemp).every(key => ["range","startup"].includes(key)) &&
      (colorTemp.startup === undefined || typeof colorTemp.startup === "boolean"),
      "unsupported color temperature options");
    const range = colorTemp.range;
    let min, max;
    if (range !== undefined) {
      check(Array.isArray(range) && range.length === 2, "light color temperature needs a literal bounded range");
      [min,max] = range;
      check(Number.isInteger(min) && Number.isInteger(max) && min > 0 && min <= max && max <= 0xfeff,
        "invalid color temperature range");
    }
    result.color_temp = {min,max,startup:colorTemp.startup ?? true,report:configureReporting ? {min:10,max:65000,change:1} : undefined};
  }
  return result;
}

function iasZone(args) {
  check(Object.keys(args).every(key=>["zoneType","zoneAttributes","endpointId","invertAlarm","zoneStatusReporting"].includes(key)),
    "IAS timers or private flags require review");
  const {zoneType,zoneAttributes,endpointId,invertAlarm=false,zoneStatusReporting} = args;
  const flags = ["alarm_1","alarm_2","battery_low","tamper"];
  check(["generic","contact","occupancy","water_leak","smoke","carbon_monoxide","vibration"].includes(zoneType)
    && Array.isArray(zoneAttributes) && zoneAttributes.length > 0 && new Set(zoneAttributes).size === zoneAttributes.length
    && zoneAttributes.every(flag=>flags.includes(flag)), "unsupported IAS flags or zone type");
  check(endpointId === undefined || (Number.isInteger(endpointId) && endpointId >= 1 && endpointId <= 240),
    "invalid IAS endpoint");
  check(typeof invertAlarm === "boolean", "invalid IAS alarm inversion");
  check(zoneStatusReporting === undefined || typeof zoneStatusReporting === "boolean" ||
    zoneStatusReporting && typeof zoneStatusReporting === "object" && !Array.isArray(zoneStatusReporting), "invalid zoneStatusReporting");
  const report = zoneStatusReporting ? reporting({min:0,max:65000,change:0,
    ...(zoneStatusReporting === true ? {} : zoneStatusReporting)}) : undefined;
  return {type:"ias_zone",zone_type:zoneType,flags:zoneAttributes,endpoint:endpointId,invert_alarm:invertAlarm,report};
}

function electricityExtend(args) {
  const keys = ["cluster", "configureReporting", "power", "voltage", "current", "energy", "acFrequency", "powerFactor"];
  check(Object.keys(args).every(key => keys.includes(key)), "unsupported electricityMeter options");
  const {cluster="both",configureReporting=true,power,voltage,current,energy,acFrequency=false,powerFactor=false} = args;
  check(typeof configureReporting === "boolean", "invalid electricityMeter reporting flag");
  check(["both","electrical","metering"].includes(cluster), "unknown electricityMeter cluster");
  check(cluster !== "metering" || power === false, "metering demand power requires a dedicated mapping");
  const measurements = [];
  function add(quantity, setting, change) {
    if (setting === false) return;
    const options = setting === undefined || setting === true ? {} : setting;
    check(options && typeof options === "object" && !Array.isArray(options) &&
      Object.keys(options).every(key => ["multiplier","divisor","min","max","change"].includes(key)), "unsupported meter quantity option");
    const {multiplier, divisor, min="10_SECONDS", max="MAX", change:rawChange} = options;
    const forced = multiplier !== undefined || divisor !== undefined;
    check(!forced || configureReporting && quantity !== "power_factor" &&
      [multiplier ?? 1, divisor ?? 1].every(v=>Number.isInteger(v) && v > 0 && v <= 0xffffff),
      "invalid fixed electricityMeter scaling");
    const report = configureReporting ? reporting({min,max,change:rawChange ?? (quantity === "power_factor" ? change : 0)}) : undefined;
    measurements.push({quantity,
      ...(forced && {fixed:{multiplier:multiplier ?? 1,divisor:divisor ?? 1}}),
      ...(report && {report}),
      ...(report && rawChange === undefined && quantity !== "power_factor" && {scaled_report_change:change}),
    });
  }
  if (cluster !== "metering") {
    add("power", power, 5);
    add("current", current, 0.05);
    add("ac_frequency", acFrequency, 1);
    add("power_factor", powerFactor, 10);
    add("voltage", voltage, 5);
  }
  if (cluster !== "electrical") add("energy", energy, 0.1);
  check(measurements.length > 0, "empty electricityMeter");
  return {type:"electricity_meter",measurements};
}

const legacyIasConverters = new Map([
  ["ias_contact_alarm_1", "contact"],
  ["ias_occupancy_alarm_1", "occupancy"],
  ["ias_water_leak_alarm_1", "water_leak"],
  ["ias_smoke_alarm_1", "smoke"],
]);

export function legacySensorProfile(definition, aliases, constants) {
  const from = property(definition, "fromZigbee");
  check(constants && from && ts.isArrayLiteralExpression(from), "unsupported legacy converter list");
  const imported = (node, kind) => ts.isIdentifier(node) && !constants.has(node.text) && aliases.get(node.text) === kind;
  const converterName = node => {
    if (ts.isPropertyAccessExpression(node) && imported(node.expression, "legacy:fromZigbee"))
      return node.name.text;
    const named = ts.isIdentifier(node) && !constants.has(node.text) && aliases.get(node.text);
    return named && named.startsWith("legacy:fromZigbee:") ? named.split(":").at(-1) : undefined;
  };
  const converters = from.elements.map(converterName);
  const zones = converters.filter(name => legacyIasConverters.has(name));
  const withBattery = converters.includes("battery");
  const measurements = converters.filter(name => ["temperature", "humidity"].includes(name));
  const environment = zones.length === 0 && measurements.length > 0 &&
    new Set(measurements).size === measurements.length && converters.length === measurements.length + Number(withBattery) &&
    staticResolver(constants).value(property(definition, "vendor")) === "Tuya";
  check(environment || zones.length === 1 && converters.length === 1 + Number(withBattery),
    "legacy converter combination requires native review");
  const zone = legacyIasConverters.get(zones[0]);
  check(!withBattery || zone !== "smoke", "legacy smoke with a separate battery converter requires review");
  const allowed = new Set(["model", "vendor", "description", "fingerprint", "zigbeeModel", "fromZigbee", "toZigbee", "exposes", "whiteLabel", "ota"]);
  check(definition.properties.every(field => ts.isPropertyAssignment(field) && allowed.delete(field.name.text)),
    "custom IAS setup or definition field requires review");
  const to = property(definition, "toZigbee");
  check(!to || ts.isArrayLiteralExpression(to) && !to.elements.length, "legacy IAS writes require review");
  const expose = property(definition, "exposes");
  check(expose && ts.isArrayLiteralExpression(expose), "custom IAS exposes require review");
  function isPresets(node) {
    if (imported(node, "legacy:presets")) return true;
    const initializer = ts.isIdentifier(node) ? constants.get(node.text)?.node : node;
    return initializer && ts.isPropertyAccessExpression(initializer) && initializer.name.text === "presets" &&
      imported(initializer.expression, "legacy:exposes");
  }
  const byKey = environment ? new Map(measurements.map(name => [name, name]))
    : new Map([[zone,"alarm_1"], ["tamper","tamper"], ["battery_low","battery_low"]]);
  if (zone === "smoke") {
    for (const name of ["supervision_reports","restore_reports","trouble","ac_status","test","battery_defect"])
      byKey.set(name,name);
  }
  const shown = new Set();
  for (const node of expose.elements) {
    check(ts.isCallExpression(node) && !node.arguments.length && ts.isPropertyAccessExpression(node.expression) &&
      isPresets(node.expression.expression) &&
      (byKey.has(node.expression.name.text) || withBattery && (
        ["battery","voltage"].includes(node.expression.name.text) || environment && node.expression.name.text === "battery_voltage")),
      "custom IAS expose requires review");
    const name = node.expression.name.text === "battery_voltage" ? "voltage" : node.expression.name.text;
    check(!shown.has(name), "duplicate legacy sensor expose");
    shown.add(name);
  }
  const ota = staticResolver(constants).value(property(definition, "ota"));
  check(ota === undefined || typeof ota === "boolean", "custom OTA source or policy requires review");
  if (environment) {
    check(measurements.every(name => shown.has(name)), "legacy measurement is not exposed");
    const features = measurements.map(name => {
      const {cluster, attribute, description, unit, scale} = presets[name];
      const [clusterId, attributes] = clusters[cluster];
      const [attributeId, type] = attributes[attribute];
      const kind = name === "humidity" ? {
        type:"transform", unit, operations:[
          {op:"require_range", min:0, max:10000},
          {op:"scale", multiply:1, divide:scale, offset:0},
        ],
      } : {type:"number", unit, divisor:scale};
      return {key:name, label:name, description, place:"card", kind,
        zcl:{cluster:clusterId, attribute:attributeId, data_type:type, report_only:true}};
    });
    if (withBattery) {
      const battery = batteryFeatures({voltage:true, percentageReporting:false});
      for (const field of battery) {
        if (!shown.has(field.key)) field.place = "hidden";
        field.zcl.report_only = true;
        features.push(field);
      }
      features.push({key:"battery_low", label:"Battery low", place:"hidden",
        kind:{type:"bit_mask", mask:0x00f03c0f}, zcl:{cluster:1, attribute:0x003e, data_type:0x1b, report_only:true}});
    }
    return {card:"sensor", features, ...(ota !== undefined && {ota})};
  }
  check(shown.has(zone), "IAS alarm is not exposed");
  const extension = {type:"ias_zone",zone_type:zone,flags:[...byKey.values()],
    hidden_flags:[...byKey].filter(([name])=>!shown.has(name)).map(([,flag])=>flag),
    ...(zone !== "smoke" && {notification_only:true}),
    ...(withBattery && {legacy_battery:{percentage:shown.has("battery"),voltage:shown.has("voltage")}})};
  return {card:"sensor", features:[], extends:[extension], ...(ota !== undefined && {ota})};
}

export function standardProfile(definition, aliases, constants, issues) {
  const attempt = (stage, component, action, fallback) => {
    try { return action(); }
    catch (error) {
      if (!issues) throw error;
      issues.push({stage, component, reason: error.message});
      return fallback;
    }
  };
  const extensions = property(definition, "extend");
  const allowed = new Set(["model", "vendor", "description", "fingerprint", "zigbeeModel", "extend", "whiteLabel", "ota"]);
  for (const field of definition.properties) {
    const name = field.name?.text ?? field.name?.getText() ?? "(spread)";
    attempt("definition", name, () => {
      check(ts.isPropertyAssignment(field) && allowed.delete(field.name.text), "custom definition field needs native review");
    });
  }
  const resolver = staticResolver(constants);
  let ota = attempt("definition", "ota", () => {
    const value = resolver.value(property(definition,"ota"));
    check(value === undefined || typeof value === "boolean", "custom OTA source or policy requires review");
    return value;
  });
  let identify = false, skipDefaultResponse = false, card = "sensor", ikeaRestore = false, ikeaUnfreeze = false, ikeaViaColor = false;
  const native = [];
  const declarations = attempt("resolution", "extend", () => resolver.extensions(extensions), []);
  const parsed = declarations.flatMap(({node:extension, scope}) => {
    const expressionName = ts.isCallExpression(extension) ? extension.expression.getText() : "(expression)";
    return attempt("resolution", expressionName, () => {
      check(ts.isCallExpression(extension) && extension.arguments.length <= 1, "unsupported Modern Extend expression");
      const {expression} = extension;
      const binding = ts.isPropertyAccessExpression(expression) ? expression.expression : expression;
      const root = ts.isPropertyAccessExpression(binding) ? binding.expression : binding;
      check(!ts.isIdentifier(root) || !scope.has(root.text), "shadowed Modern Extend import");
      const philips = ts.isPropertyAccessExpression(binding) && binding.name.text === "m" &&
        aliases.get(binding.expression.getText()) === "philips:namespace";
      let extensionName = philips && ts.isPropertyAccessExpression(expression) ? `philips:${expression.name.text}`
        : ts.isPropertyAccessExpression(expression) && aliases.get(binding.getText()) === "*"
        ? expression.name.text : ts.isIdentifier(expression) ? aliases.get(expression.text) : undefined;
      check(extensionName && extensionName !== "*", "unsupported Modern Extend expression");
      let input = extension.arguments.length ? resolver.value(extension.arguments[0], scope) : {};
      if (extensionName === "philips:onOff") {
        // The upstream wrapper registers a custom cluster in the JS stack and defaults OTA to true.
        // The wire behavior is the standard On/Off extension; Zhub needs no cluster registration.
        extensionName = "onOff";
        input = {ota:true, ...input};
      }
      return [[extensionName, input]];
    }, []);
  });
  const endpointSettings = parsed.filter(([name])=>name === "deviceEndpoints");
  attempt("composition", "deviceEndpoints", () => check(endpointSettings.length <= 1, "duplicate endpoint map"));
  const endpoints = endpointSettings[0]?.[1];
  if (endpoints) {
    attempt("composition", "deviceEndpoints", () => {
      check(Object.keys(endpoints).length === 1 && endpoints.endpoints && typeof endpoints.endpoints === "object" &&
        !Array.isArray(endpoints.endpoints) && Object.keys(endpoints.endpoints).length > 0, "unsupported endpoint map");
      const entries = Object.entries(endpoints.endpoints);
      check(entries.every(([name,id]) => /^[a-z0-9][a-z0-9_]*$/.test(name) &&
        Number.isInteger(id) && id >= 1 && id <= 240) &&
        new Set(entries.map(([,id])=>id)).size === entries.length, "invalid endpoint map");
    });
  }
  const features = parsed.flatMap(args => {
    const [name, options] = args;
    const size = issues?.length;
    const result = attempt("converter", name, () => convertExtension(args), []);
    if (issues && issues.length > size && options && typeof options === "object") {
      issues.at(-1).options = Object.keys(options).sort();
    }
    return result;
  });
  function convertExtension([extensionName,rawOptions]) {
    let input = rawOptions;
    if (["light","onOff"].includes(extensionName) && rawOptions && Object.hasOwn(rawOptions,"ota")) {
      const {ota: option,...remaining} = rawOptions;
      check(typeof option === "boolean" && (ota === undefined || ota === option), "custom or conflicting OTA option");
      ota=option;
      input=remaining;
    }
    if (extensionName === "philips:light") {
      const {hueEffect = true, gradient, ota: wrapperOta = true, color, ...rest} = input;
      check(gradient === undefined || typeof gradient === "boolean", "Philips gradient wrapper has unsupported extra effects");
      check(hueEffect === true, "Philips light wrapper without Hue effects requires separate behavior");
      check(typeof wrapperOta === "boolean" && (ota === undefined || ota === wrapperOta), "conflicting Philips OTA policy");
      ota = wrapperOta;
      card = "light";
      const colorOptions = color === true ? {} : color;
      check(color === undefined || color === false || (colorOptions && typeof colorOptions === "object" && !Array.isArray(colorOptions)), "invalid Philips color options");
      const light = lightExtend({turnsOffAtBrightness1:true, ...rest, effect:false,
        ...(color && {color:{modes:["xy","hs"],enhancedHue:true,...colorOptions}})});
      native.push(light, {type:"philips_effects",color:Boolean(light.color), ...(gradient && {gradient:true})});
      return [];
    }
    if (extensionName === "ikea:emptyCluster") {
      check(Object.keys(input).length === 0, "unexpected IKEA cluster options");
      return [];
    }
    if (extensionName === "ikea:light") {
      const {colorTemp, levelConfig, ota: _wrapperOverridesOta, ...rest} = input;
      check(levelConfig === undefined ||
        (Object.keys(levelConfig).length === 1 && Array.isArray(levelConfig.features) &&
          levelConfig.features.length === 2 && levelConfig.features.includes("execute_if_off") &&
          levelConfig.features.includes("current_level_startup")),
        "IKEA light wrapper requires custom level configuration");
      const {viaColor, ...colorTempOptions} = typeof colorTemp === "object" && colorTemp !== null ? colorTemp : {};
      check(viaColor === undefined || (viaColor === true && rest.color === true), "invalid IKEA viaColor configuration");
      check(!viaColor || Array.isArray(colorTempOptions.range), "IKEA viaColor requires a literal color temperature range");
      ikeaViaColor = viaColor === true;
      check(ota === undefined || ota === true, "conflicting IKEA OTA policy");
      check(!ikeaRestore, "duplicate IKEA light wrapper");
      ota = true;
      card = "light";
      const light = lightExtend({...rest, ...(colorTemp && {colorTemp:colorTemp === true ? {range:[250,454]} : colorTempOptions})});
      ikeaRestore = true;
      ikeaUnfreeze = Boolean(light.color || light.color_temp);
      native.push(light, {type:"ikea_light_config", color_options:Boolean(light.color_temp && !light.color)});
      return [];
    }
    if (extensionName === "deviceEndpoints") return [];
    if (extensionName === "skipDefaultResponse") {
      check(!skipDefaultResponse && Object.keys(input).length === 0, "invalid skipDefaultResponse extension");
      skipDefaultResponse = true;
      return [];
    }
    if (extensionName === "iasZoneAlarm") {
      native.push(iasZone(input));
      return [];
    }
    if (extensionName === "electricityMeter") {
      native.push(electricityExtend(input));
      return [];
    }
    if (extensionName === "battery") return batteryFeatures(input);
    if (extensionName === "commandsOnOff") {
      check(!native.some(extension=>extension.type === "remote_on_off"), "duplicate remote actions");
      native.push(onOffRemote(input, endpoints?.endpoints));
      return [];
    }
    if (extensionName === "onOff") {
      card = "outlet";
      native.push(switchFeatures(input, endpoints?.endpoints));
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
    const allowed = new Set(["name", "label", "description", "cluster", "attribute", "unit", "scale", "access", "reporting", "valueMin", "valueMax", "valueStep", "entityCategory", "valueOn", "valueOff", "lookup", "zigbeeCommandOptions", "endpointNames", "endpointName"]);
    check(args && Object.keys(input).every(key => allowed.has(key)), "unsupported attribute option");
    const cluster = Object.hasOwn(clusters,args.cluster) ? clusters[args.cluster] : undefined;
    const command = args.zigbeeCommandOptions;
    const manufacturer = command?.manufacturerCode;
    check(command === undefined || (command && Object.keys(command).length === 1 &&
      Number.isInteger(manufacturer) && manufacturer > 0 && manufacturer <= 65535), "unsupported Zigbee command options");
    const raw = args.attribute && typeof args.attribute === "object";
    if (raw) {
      check(Object.keys(args.attribute).length === 2 &&
        Number.isInteger(args.attribute.ID) && args.attribute.ID >= (manufacturer ? 0 : 256) && args.attribute.ID <= 65535 &&
        [0x10,0x18,0x19,0x20,0x21,0x23,0x28,0x29,0x30].includes(args.attribute.type), "unsupported raw ZCL attribute");
    }
    const attribute = raw ? [args.attribute.ID,args.attribute.type] : cluster?.[1][args.attribute];
    check(cluster && attribute && typeof args.name === "string" && typeof args.description === "string", "unknown standard ZCL attribute");
    const access = args.access ?? "ALL";
    check(["STATE", "STATE_GET", "STATE_SET", "ALL"].includes(access), "unsupported access flags");
    const writable = ["STATE_SET", "ALL"].includes(access);
    const float = attribute[1] === 0x39;
    check(!float || (!writable && extensionName !== "enumLookup" && extensionName !== "binary"),
      "float attributes must be read-only numeric measurements");
    const zcl = { cluster: cluster[0], attribute: attribute[0], data_type: attribute[1], manufacturer, report: reporting(args.reporting, float) };
    const place = args.entityCategory ?? (writable ? "config" : "card");
    check(["card", "config", "diagnostic"].includes(place), "unsupported entity category");
    let kind, mqtt_on_off;
    if (extensionName === "enumLookup") {
      check(args.lookup && Object.values(args.lookup).every(value => Number.isInteger(value) && value >= 0 && value <= 255), "unsupported enum lookup");
      kind = { type: "enum", options: Object.entries(args.lookup).map(([value, raw]) => ({ raw, value })) };
    } else if (extensionName === "binary") {
      const token = args.valueOn?.[0] === "ON" && args.valueOff?.[0] === "OFF";
      check((token || (args.valueOn?.[0] === true && args.valueOff?.[0] === false)) &&
        args.valueOn?.[1] === 1 && args.valueOff?.[1] === 0, "unsupported binary MQTT values");
      mqtt_on_off = token || undefined;
      kind = { type: "binary", on: 1, off: 0 };
    } else {
      check(Number.isFinite(args.scale ?? 1) && (args.scale ?? 1) > 0, "unsupported scale");
      if (raw && writable)
        check(Number.isFinite(args.valueMin) && Number.isFinite(args.valueMax) &&
          args.valueMin <= args.valueMax, "raw writable attribute requires explicit bounds");
      kind = { type: "number", unit: args.unit ?? "", divisor: args.scale ?? 1,
        min: args.valueMin, max: args.valueMax, step: args.valueStep };
    }
    const field = {key:args.name,label:args.label ?? args.name,description:args.description,place,writable,kind,zcl,mqtt_on_off};
    const names = args.endpointNames ?? (typeof args.endpointName === "string" ? [args.endpointName] : args.endpointName);
    check(args.endpointNames === undefined || args.endpointName === undefined, "ambiguous feature endpoint");
    if (!endpoints) {
      check(names === undefined, "named feature endpoints require deviceEndpoints");
      return field;
    }
    check(Array.isArray(names) && names.length > 0 && new Set(names).size === names.length &&
      names.every(name => typeof name === "string" && Object.hasOwn(endpoints.endpoints,name)),
      "multi-endpoint attribute needs explicit known names");
    return names.map(name=>({...field,key:`${field.key}_${name}`,label:`${field.label} (${name})`,
      zcl:{...zcl,endpoint:endpoints.endpoints[name]}}));
  }
  attempt("composition", "native endpoints", () => check(!endpoints || native.every(extension=>["relay_bank","remote_on_off"].includes(extension.type)), "native commands with endpoints need an explicit mapping"));
  attempt("composition", "feature names", () => check(
    (issues?.length || features.length || native.length) && new Set(features.map(feature => feature.key)).size === features.length,
    "missing or duplicate feature names"));
  if (issues) return; // Diagnostic runs never return a usable profile.
  return {card, features, ...(ota !== undefined && {ota}), ...(native.length && {extends:native}), ...(skipDefaultResponse && {skip_default_response:true}), ...(ikeaRestore && {ikea_restore_on_announce:true,ikea_off_transition:true}), ...(ikeaUnfreeze && {ikea_unfreeze:true}), ...(ikeaViaColor && {ikea_via_color:true})};
}
