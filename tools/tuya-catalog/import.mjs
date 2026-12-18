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
  "e.occupancy": { key: "occupancy", label: "Occupancy", binary: true },
  "e.co2": { key: "co2", label: "CO2", unit: "ppm" },
  "e.pressure": { key: "pressure", label: "Pressure", unit: "hPa" },
  "e.power": { key: "power", label: "Power", unit: "W" },
  "e.current": { key: "current", label: "Current", unit: "A" },
  "e.voltage": { key: "voltage", label: "Voltage", unit: "V" },
  "e.energy": { key: "energy", label: "Energy", unit: "kWh" },
  "e.produced_energy": {key:"produced_energy",label:"Produced energy",unit:"kWh",description:"Sum of produced energy"},
  "e.power_factor": {key:"power_factor",label:"Power factor",unit:"",description:"Instantaneous measured power factor"},
  "e.ac_frequency": {key:"ac_frequency",label:"AC frequency",unit:"Hz",description:"Measured electrical AC frequency"},
  "e.co": {key:"co",label:"CO",unit:"ppm",description:"The measured CO (carbon monoxide) value"},
  "e.voc": { key: "voc", label: "VOC", unit: "µg/m³" },
  "e.pm1": { key: "pm1", label: "PM1", unit: "µg/m³" },
  "e.pm10": { key: "pm10", label: "PM10", unit: "µg/m³" },
  "e.pm25": { key: "pm25", label: "PM2.5", unit: "µg/m³" },
  "e.formaldehyd": { key: "formaldehyd", label: "Formaldehyde", unit: "mg/m³" },
  "e.soil_moisture": { key: "soil_moisture", label: "Soil moisture", unit: "%" },
  "e.battery": { key: "battery", label: "Battery", unit: "%", place: "diagnostic" },
  "e.battery_low": { key: "battery_low", label: "Battery low", binary: true, place: "diagnostic" },
  "e.tamper": { key: "tamper", label: "Tamper", binary: true },
  "e.smoke": { key: "smoke", label: "Smoke", binary: true },
  "e.gas": { key: "gas", label: "Gas", binary: true },
  "e.carbon_monoxide": { key: "carbon_monoxide", label: "Carbon monoxide", binary: true },
  "e.test": { key: "test", label: "Test", binary: true },
  "tuya.exposes.gasValue": {key:"gas_value",label:"Gas value",unit:"",description:"Measured gas concentration"},
  "tuya.exposes.selfTest": {key:"self_test",label:"Self test",binary:true,writable:true,place:"config",
    description:"Indicates whether the device is being self-tested"},
  "tuya.exposes.selfTestResult": {key:"self_test_result",label:"Self test result",enumValues:["checking","success","failure","others"],
    description:"Result of the self-test"},
  "tuya.exposes.silence": {key:"silence",label:"Silence",binary:true,writable:true,place:"config",description:"Silence the alarm"},
  "tuya.exposes.faultAlarm": { key: "fault_alarm", label: "Fault alarm", binary: true, place: "diagnostic" },
  "e.vibration": { key: "vibration", label: "Vibration", binary: true, description: "Indicates whether the device detected vibration" },
  "e.tilt": { key: "tilt", label: "Tilt", binary: true, description: "Indicates whether the device detected tilt" },
  "e.contact": { key: "contact", label: "Contact", binary: true },
  "e.switch": { key: "state", localKey: "on", label: "State", binary: true, writable: true },
  "tuya.exposes.switch": {key:"state",localKey:"on",label:"State",binary:true,writable:true,reportOnlyState:true},
  "tuya.exposes.switchType": { key: "switch_type", label: "Switch type", place: "config", writable: true, enumValues: ["toggle", "state", "momentary"] },
  "tuya.exposes.batteryState": { key: "battery_state", label: "Battery state", place: "diagnostic" },
  "tuya.exposes.temperatureUnit": { key: "temperature_unit", label: "Temperature unit", place: "config", writable: true },
  "tuya.exposes.temperatureCalibration": {key:"temperature_calibration",label:"Temperature calibration",
    unit:"°C",place:"config",writable:true,limits:{min:-2,max:2,step:0.1},description:"Temperature calibration"},
  "tuya.exposes.humidityCalibration": {key:"humidity_calibration",label:"Humidity calibration",
    unit:"%",place:"config",writable:true,limits:{min:-30,max:30,step:1},description:"Humidity calibration"},
  "tuya.exposes.soilCalibration": {key:"soil_calibration",label:"Soil moisture calibration",unit:"%",place:"config",writable:true,
    limits:{min:-30,max:30,step:1},description:"Offset for measured soil moisture"},
  "tuya.exposes.soilWarning": {key:"soil_warning",label:"Soil warning",unit:"%",place:"config",writable:true,
    limits:{min:0,max:100,step:1},description:"Soil water shortage humidity value"},
};

const phaseExposes = {
  voltageWithPhase: ["voltage","Voltage","V","Measured electrical potential value"],
  powerWithPhase: ["power","Power","W","Instantaneous measured power"],
  currentWithPhase: ["current","Current","A","Instantaneous measured electrical current"],
  powerFactorWithPhase: ["power_factor","Power factor","%","Instantaneous measured power factor"],
  energyWithPhase: ["energy","Energy","kWh","Sum of consumed energy"],
  energyProducedWithPhase: ["energy_produced","Energy produced","kWh","Sum of produced energy"],
};

const converters = {
  raw: (expose) => expose.binary && !expose.mqttOnOff
    ? binaryExpose(expose, 1, 0) : numericExpose(expose, 1),
  divideBy2: (expose) => numericExpose(expose, 2),
  divideBy10FromOnly: expose => readOnlyScale(expose, 1, 10),
  multiplyBy10: expose => readOnlyScale(expose, 10, 1),
  divideBy1000: (expose) => numericExpose(expose, 1000),
  divideBy10: (expose) => numericExpose(expose, 10),
  divideBy100: (expose) => numericExpose(expose, 100),
  onOff: (expose) => binaryExpose(expose, 1, 0),
  trueFalseInvert: (expose) => binaryExpose(expose, 0, 1),
  trueFalse0: (expose) => readOnlyBinary(expose, 0),
  trueFalse1: (expose) => readOnlyBinary(expose, 1),
  twosComplement8Bit: expose => readOnlySigned(expose, 8, 1),
  twosComplement8BitScaled10x: expose => readOnlySigned(expose, 8, 10),
  trueFalseEnum0: (expose) => readOnlyBinary(expose, 0, "enum"),
  trueFalseEnum1: (expose) => readOnlyBinary(expose, 1, "enum"),
  onOffEnumOn0: (expose) => binaryExpose(expose, 0, 1, "enum"),
  onOffEnumOn1: (expose) => binaryExpose(expose, 1, 0, "enum"),
  switchType: (expose) => checkedEnum(expose, "switch_type", ["momentary", "toggle", "state"]),
  switchType2: (expose) => checkedEnum(expose, "switch_type", ["toggle", "state", "momentary"]),
  backlightModeOffNormalInverted: (expose) => checkedEnum(expose, "backlight_mode", ["off", "normal", "inverted"]),
  backlightModeOffLowMediumHigh: (expose) => checkedEnum(expose, "backlight_mode", ["off", "low", "medium", "high"]),
  temperature_humidity_alarm: expose => {
    const labels=["lower_alarm","upper_alarm","cancel"];
    requireThat(["temperature_alarm","humidity_alarm"].includes(expose.key) && !expose.writable,
      `unsupported temperature/humidity alarm ${expose.key}`);
    return checkedEnum(expose,expose.key,labels);
  },
  batteryState: (expose) => enumExpose(expose, "battery_state", "number", ["low", "medium", "high"]),
  selfTestResult: expose => enumExpose(expose, "self_test_result", "number", ["checking","success","failure","others"]),
  countdown: (expose) => numericExpose(expose, 1),
  powerOnBehavior: (expose) => enumExpose(expose, "power_on_behavior", "number", ["off", "on", "previous"]),
  powerOnBehaviorEnum: (expose) => enumExpose(expose, "power_on_behavior", "enum", ["off", "on", "previous"]),
  temperatureUnit: (expose) => enumExpose(expose, "temperature_unit", "number", ["celsius", "fahrenheit"]),
  temperatureUnitEnum: (expose) => enumExpose(expose, "temperature_unit", "enum", ["celsius", "fahrenheit"]),
};

function requireThat(condition, message) {
  if (!condition) throw new Error(message);
}

function numericExpose(expose, divisor) {
  requireThat(expose.unit !== undefined, `numeric converter on ${expose.key}`);
  if (expose.writable && expose.limits?.step === undefined) {
    const {min,max} = expose.limits ?? {};
    const knownGrid = expose.generated && [1,10,100].includes(divisor) &&
      Number.isFinite(min) && Number.isFinite(max) && min >= 0 && min <= max &&
      Number.isSafeInteger(min * divisor) && Number.isSafeInteger(max * divisor) &&
      max * divisor <= 0x7fffffff;
    if (knownGrid) return {...number(expose.unit,divisor),...expose.limits};
    requireThat(divisor === 1 && Number.isSafeInteger(min) && Number.isSafeInteger(max),
      `wire step is unknown for ${expose.key}`);
    return { ...number(expose.unit), ...expose.limits, step:1 };
  }
  return { ...number(expose.unit, divisor), ...expose.limits };
}

function readOnlyScale(expose, multiply, divide) {
  requireThat(expose.unit !== undefined && !expose.writable,
    `read-only transform requires a read-only numeric expose: ${expose.key}`);
  return {type:"transform", unit:expose.unit, ...expose.limits, operations:[{op:"scale",multiply,divide,offset:0}]};
}

function readOnlySigned(expose, width, divide) {
  requireThat(Number.isInteger(width) && width >= 1 && width <= 32, "invalid Tuya signed width");
  const kind = readOnlyScale(expose, 1, divide);
  kind.operations.unshift({op:"signed",width});
  return kind;
}

function parameterizedConverter(expose, converter) {
  const name = converter.expression.getText();
  const [argument, scale] = converter.arguments;
  requireThat(argument && ts.isNumericLiteral(argument) && (scale === undefined || ts.isNumericLiteral(scale)),
    "dynamic Tuya scaling parameters");
  const value = Number(argument.text);
  requireThat(Number.isFinite(value) && value > 0, "invalid Tuya scaling parameter");
  if (name === "tuya.valueConverterBasic.twosComplementWithBitsizeScaled") {
    requireThat(converter.arguments.length <= 2 && (!scale || Number(scale.text) > 0), "invalid Tuya signed scale");
    return readOnlySigned(expose, value, scale ? Number(scale.text) : 1);
  }
  requireThat(converter.arguments.length === 1, "unexpected Tuya scale parameters");
  if (name === "tuya.valueConverterBasic.divideByFromOnly")
    return readOnlyScale(expose, 1, value);
  if (name === "tuya.valueConverterBasic.multiplyBy")
    return readOnlyScale(expose, value, 1);
  if (!expose.writable) return readOnlyScale(expose, 1, value);
  requireThat(Number.isSafeInteger(value), "writable Tuya divisor must be an integer");
  return numericExpose(expose, value);
}

const scalingCalls = new Set(["tuya.valueConverterBasic.divideBy", "tuya.valueConverterBasic.divideByFromOnly",
  "tuya.valueConverterBasic.multiplyBy", "tuya.valueConverterBasic.twosComplementWithBitsizeScaled"]);

function binaryExpose(expose, on, off, wire = "bool") {
  requireThat(expose.binary, `binary converter on ${expose.key}`);
  return { type: "binary", wire, on, off };
}

function readOnlyBinary(expose, on, wire = "number") {
  requireThat(expose.binary && !expose.writable, `expected read-only binary expose ${expose.key}`);
  return { type: "binary", wire, on, off: 1 - on };
}

function enumExpose(expose, key, wire, values) {
  requireThat((expose.baseKey ?? expose.key) === key, `enum converter on ${expose.key}`);
  return enumeration(wire, values);
}

function checkedEnum(expose, key, values) {
  requireThat(expose.enumValues?.length === values.length &&
    values.every(value => expose.enumValues.includes(value)), `enum converter does not match expose ${expose.key}`);
  return enumExpose(expose, key, "enum", values);
}

function literalLookup(expose, converter) {
  const [map] = converter.arguments;
  const labels = expose.mqttOnOff ? ["ON", "OFF"] : expose.enumValues;
  requireThat(converter.arguments.length === 1 && ts.isObjectLiteralExpression(map) && labels,
    "lookup requires literal exposed options and a fixed mapping");
  let wire;
  const options = map.properties.map(entry => {
    requireThat(ts.isPropertyAssignment(entry) && (ts.isIdentifier(entry.name) || ts.isStringLiteral(entry.name)),
      "dynamic lookup option");
    const value = entry.name.text;
    const node = entry.initializer;
    const wrapped = call(node, "tuya.enum") && node.arguments.length === 1;
    const raw = wrapped ? node.arguments[0] : node;
    const type = wrapped ? "enum" : "number";
    requireThat(ts.isNumericLiteral(raw) && (wire === undefined || type === wire), "invalid or mixed lookup wire types");
    wire = type;
    const numeric = Number(raw.text);
    requireThat(Number.isInteger(numeric) && numeric >= 0 && numeric <= 255, "lookup value outside supported range");
    return {raw: numeric, value};
  });
  requireThat(options.length === labels.length &&
    new Set(options.map(option => option.raw)).size === options.length &&
    labels.every(value => options.some(option => option.value === value)), "lookup does not match exposed values");
  if (expose.mqttOnOff) {
    const codes = Object.fromEntries(options.map(({raw,value})=>[value,raw]));
    return {...binaryExpose(expose, codes.ON, codes.OFF, wire),strict:true};
  }
  return {type:"enum", wire, options};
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

function displayName(definition, manufacturer, zigbeeModel) {
  const labels = property(definition, "whiteLabel");
  if (labels && ts.isArrayLiteralExpression(labels)) {
    for (const label of labels.elements) {
      if (ts.isObjectLiteralExpression(label)) {
        const fingerprints = property(label, "fingerprint");
        if (fingerprints && ts.isArrayLiteralExpression(fingerprints) && fingerprints.elements.some((fingerprint) => {
          if (!ts.isObjectLiteralExpression(fingerprint) || !fingerprint.properties.length) return false;
          return fingerprint.properties.every(field =>
            ts.isPropertyAssignment(field) && ts.isStringLiteral(field.initializer) &&
            ((field.name.getText() === "manufacturerName" && field.initializer.text === manufacturer) ||
             (field.name.getText() === "modelID" && field.initializer.text === zigbeeModel)));
        })) return literal(property(label, "model"), "white-label model");
        continue;
      }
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
    requireThat(/^l(?:[1-9]|1[0-2])$/.test(channel) && !channels.has(channel) && Number.isInteger(endpoint) && endpoint >= 1 && endpoint <= 240,
      `unsupported relay endpoint ${channel}`);
    channels.set(channel, endpoint);
  }
  const endpoints = new Set(channels.values());
  requireThat(channels.size >= 2 && endpoints.size === 1, "expected relays sharing one Tuya endpoint");
  return { channels, endpoint: endpoints.values().next().value };
}

function endpointExpose(node) {
  requireThat(ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)
    && node.expression.name.text === "withEndpoint" && node.arguments.length === 1, "expected an expose with an endpoint");
  return { factory: node.expression.expression, endpoint: node.arguments[0] };
}

function switchEndpoint(node) {
  const { factory, endpoint } = endpointExpose(node);
  requireThat((call(factory, "e.switch") || call(factory, "tuya.exposes.switch")) && factory.arguments.length === 0,
    "expected an unmodified switch expose");
  return endpoint;
}

function relayFeature(channel, channels) {
  requireThat(channels.has(channel), `unsupported relay expose ${channel}`);
  return { key: `state_${channel}`, label: `Relay ${channel.slice(1)}`, binary: true, writable: true };
}

function powerOnBehavior(node, channel) {
  requireThat(ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)
    && node.expression.name.text === "withAccess" && node.arguments.length === 1
    && node.arguments[0].getText() === "ea.STATE_SET", "unsupported power-on behavior access");
  const factory = node.expression.expression;
  requireThat(call(factory, "e.power_on_behavior") && factory.arguments.length === (channel ? 1 : 0),
    "unsupported power-on behavior expose");
  if (channel) {
    const values = items(factory.arguments[0], "power-on behavior values").map((value) => literal(value, "power-on behavior value"));
    requireThat(values.length === 3 && values.join(",") === "off,on,previous", "unsupported power-on behavior values");
  }
  return {
    baseKey: "power_on_behavior", key: channel ? `power_on_behavior_${channel}` : "power_on_behavior",
    label: channel ? `Power-on behavior · Relay ${channel.slice(1)}` : "Power-on behavior",
    writable: true, place: "config",
  };
}

function relayExpose(node, channels, mappedChannel) {
  if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) && node.expression.name.text === "setAccess") {
    const [key, access] = node.arguments;
    requireThat(node.arguments.length === 2 && literal(key, "relay access property") === "state"
      && access.getText() === "ea.STATE_SET", "unsupported relay access");
    node = node.expression.expression;
  }
  if (!mappedChannel && ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)
    && node.expression.name.text === "withAccess") {
    return powerOnBehavior(node);
  }
  const { factory, endpoint } = endpointExpose(node);
  let channel;
  if (mappedChannel) {
    requireThat(ts.isIdentifier(endpoint) && endpoint.text === mappedChannel.parameter, "invalid mapped relay endpoint");
    channel = mappedChannel.channel;
  } else {
    channel = literal(endpoint, "relay channel");
  }
  requireThat(channels.has(channel), `unsupported relay expose ${channel}`);
  if (call(factory, "tuya.exposes.countdown") && factory.arguments.length === 0) {
    return {
      key: `countdown_${channel}`, label: `Countdown · Relay ${channel.slice(1)}`, writable: true, place: "config",
      unit: "s", limits: { min: 0, max: 43200, step: 1 },
      description: "Toggle the relay after the specified duration (one-time action)",
    };
  }
  if (ts.isCallExpression(factory) && ts.isPropertyAccessExpression(factory.expression)
    && factory.expression.name.text === "withAccess") {
    return powerOnBehavior(factory, channel);
  }
  switchEndpoint(node);
  return relayFeature(channel, channels);
}

function mappedRelayExposes(node, channels) {
  const callNode = node.expression;
  requireThat(ts.isCallExpression(callNode) && ts.isPropertyAccessExpression(callNode.expression)
    && callNode.expression.name.text === "map" && callNode.arguments.length === 1, "unsupported mapped relay exposes");
  const entries = items(callNode.expression.expression, "relay channels");
  const map = callNode.arguments[0];
  requireThat(ts.isArrowFunction(map) && !map.modifiers?.length && map.parameters.length === 1
    && ts.isIdentifier(map.parameters[0].name) && !map.parameters[0].initializer && !map.parameters[0].dotDotDotToken,
    "expected a relay generator over literal channels");
  const parameter = map.parameters[0].name.text;
  return entries.map((entry) => relayExpose(map.body, channels, { parameter, channel: literal(entry, "relay channel") }));
}

function relayExposes(nodes, channels) {
  if (nodes.length !== 1 || !ts.isSpreadElement(nodes[0]) || !call(nodes[0].expression, "Array.from")) {
    const features = nodes.flatMap((node) => ts.isSpreadElement(node)
      ? mappedRelayExposes(node, channels) : [relayExpose(node, channels)]);
    const switches = new Set(features.filter((feature) => feature.binary).map((feature) => feature.key));
    requireThat(switches.size === channels.size, "missing relay expose");
    return features;
  }
  // Match Zigbee2MQTT's fixed Array.from pattern without executing its code.
  const generator = nodes[0].expression;
  requireThat(call(generator, "Array.from") && generator.arguments.length === 2, "unsupported generated relay exposes");
  const [lengthSpec, map] = generator.arguments;
  const lengthNode = property(lengthSpec, "length");
  requireThat(lengthSpec.properties?.length === 1 && lengthNode && ts.isNumericLiteral(lengthNode), "expected a literal relay count");
  const count = Number(lengthNode.text);
  requireThat(Number.isInteger(count) && count >= 2 && count <= channels.size, "invalid generated relay count");
  requireThat(ts.isArrowFunction(map) && !map.modifiers?.length && map.parameters.length === 2
    && map.parameters.every((param) => ts.isIdentifier(param.name) && !param.initializer && !param.dotDotDotToken),
    "expected an indexed relay generator");
  const index = map.parameters[1].name.text;
  const template = switchEndpoint(map.body);
  requireThat(ts.isTemplateExpression(template) && template.head.text === "l" && template.templateSpans.length === 1
    && template.templateSpans[0].literal.text === "", "invalid generated relay channel");
  const expression = template.templateSpans[0].expression;
  requireThat(ts.isBinaryExpression(expression) && expression.operatorToken.kind === ts.SyntaxKind.PlusToken
    && ts.isIdentifier(expression.left) && expression.left.text === index
    && ts.isNumericLiteral(expression.right) && Number(expression.right.text) === 1, "invalid relay channel index");
  // Some devices list trailing endpoint aliases with no exposed or mapped relay.
  return Array.from({ length: count }, (_, i) => relayFeature(`l${i + 1}`, channels));
}

function standaloneExpose(node) {
  if (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
    const factory = node.expression.expression;
    if (call(factory, "e.switch") && node.expression.name.text === "setAccess") {
      const [key, access] = node.arguments;
      requireThat(factory.arguments.length === 0 && node.arguments.length === 2 &&
        literal(key, "switch access property") === "state" && access.getText() === "ea.STATE_SET", "unsupported switch access");
      return {...exposes["tuya.exposes.switch"]};
    }
    if (call(factory, "e.power_on_behavior") && node.expression.name.text === "withAccess") return powerOnBehavior(node);
  }
  const methods = new Map();
  const presets = [];
  while (ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression)) {
    const name = node.expression.name.text;
    if (!name.startsWith("with")) break;
    if (name === "withPreset") {
      const [label, value, description] = node.arguments;
      const negative = value && ts.isPrefixUnaryExpression(value) && value.operator === ts.SyntaxKind.MinusToken;
      const number = negative ? value.operand : value;
      requireThat(node.arguments.length === 3 && number && ts.isNumericLiteral(number), "unsupported numeric preset");
      presets.unshift({name:literal(label,"preset name"),value:Number(number.text) * (negative ? -1 : 1),
        description:literal(description,"preset description")});
      node = node.expression.expression;
      continue;
    }
    requireThat(node.arguments.length === 1 && !methods.has(name), `unsupported expose option ${name}`);
    methods.set(name, node.arguments[0]);
    node = node.expression.expression;
  }
  requireThat(ts.isCallExpression(node), `unsupported expose ${node.getText()}`);
  const name = node.expression.getText().replace(/\s/g, "");
  const description = methods.has("withDescription") ? literal(methods.get("withDescription"), "description") : undefined;
  methods.delete("withDescription");
  requireThat(!presets.length || name === "e.numeric", "presets require a numeric expose");
  const phaseFactory = name.startsWith("tuya.exposes.") && name.slice("tuya.exposes.".length);
  if (phaseFactory && Object.hasOwn(phaseExposes, phaseFactory)) {
    const phase = literal(node.arguments[0], "phase");
    requireThat(node.arguments.length === 1 && methods.size === 0 && ["a","b","c","l1","l2","l3"].includes(phase),
      `unsupported phase expose ${name}`);
    const [key, label, unit, detail] = phaseExposes[phaseFactory];
    const displayPhase = phase.toUpperCase();
    return {key:`${key}_${phase}`,label:`${label} · ${displayPhase}`,unit,
      description:description ?? `${detail} (phase ${displayPhase})`};
  }
  if (Object.hasOwn(exposes, name)) {
    const preset = exposes[name];
    const override = methods.get("withUnit");
    if (override && preset.unit !== undefined && !preset.writable) methods.delete("withUnit");
    requireThat(node.arguments.length === 0 && methods.size === 0, `unsupported expose ${name}`);
    return { ...preset, ...(override && {unit:literal(override,"unit").replace("℃","°C")}), description:description ?? preset.description };
  }
  requireThat(name === "e.numeric" || name === "e.binary" || name === "e.enum", `unsupported expose ${name}`);
  const [propertyName, access, on, off] = node.arguments;
  const key = literal(propertyName, "feature name");
  requireThat(/^[a-z][a-z0-9_]*$/.test(key), `invalid feature name ${key}`);
  const mode = access?.getText();
  requireThat(mode === "ea.STATE" || mode === "ea.STATE_SET", `unsupported access for ${key}`);
  const writable = mode === "ea.STATE_SET";
  const label = methods.has("withLabel") ? literal(methods.get("withLabel"), "feature label")
    : key.replaceAll("_", " ").replace(/^./, (initial) => initial.toUpperCase());
  methods.delete("withLabel");
  const feature = { key, label, description, writable, place: writable ? "config" : "card" };
  if (name === "e.binary") {
    if (on?.kind === ts.SyntaxKind.TrueKeyword && off?.kind === ts.SyntaxKind.FalseKeyword) {
      requireThat(node.arguments.length === 4 && methods.size === 0, `unsupported binary expose ${key}`);
      return { ...feature, binary: true };
    }
    requireThat(node.arguments.length === 4 && literal(on, "on value") === "ON"
      && literal(off, "off value") === "OFF" && methods.size === 0, `unsupported binary expose ${key}`);
    return { ...feature, binary: true, mqttOnOff: true };
  }
  if (name === "e.enum") {
    const enumValues = items(on, "enum options").map(value => literal(value, "enum option"));
    const category = methods.has("withCategory") ? literal(methods.get("withCategory"), "enum category") : feature.place;
    methods.delete("withCategory");
    requireThat(["config", "diagnostic", "card"].includes(category) && node.arguments.length === 3 && methods.size === 0 && enumValues.length &&
      new Set(enumValues).size === enumValues.length, `unsupported enum expose ${key}`);
    return { ...feature, enumValues, place: category };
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
    && limits.min <= limits.max && (limits.step === undefined || limits.step > 0)), `missing or invalid numeric bounds for ${key}`);
  requireThat(!presets.length || writable && presets.length <= 16 && new Set(presets.map(preset=>preset.name)).size === presets.length &&
    presets.every(preset=>preset.name.length > 0 && preset.name.length <= 64 && preset.description.length <= 512 &&
      Number.isFinite(preset.value) && preset.value >= limits.min && preset.value <= limits.max), `invalid presets for ${key}`);
  return { ...feature, unit, limits, ...(presets.length && {presets}) };
}

function announceQuery(option, manufacturer) {
  if (!option) return false;
  if (option.kind === ts.SyntaxKind.TrueKeyword) return true;
  // Specialize a single literal manufacturer comparison for the exact fingerprint.
  // Other closures may depend on device state, firmware or the clock.
  requireThat(manufacturer && ts.isArrowFunction(option) && option.parameters.length === 1 &&
    ts.isIdentifier(option.parameters[0].name) && !option.parameters[0].initializer &&
    !option.parameters[0].dotDotDotToken && !option.modifiers?.length, "unsupported Tuya announce predicate");
  const body = option.body;
  requireThat(ts.isBinaryExpression(body) &&
    [ts.SyntaxKind.EqualsEqualsEqualsToken, ts.SyntaxKind.ExclamationEqualsEqualsToken].includes(body.operatorToken.kind) &&
    ts.isPropertyAccessExpression(body.left) && !body.left.questionDotToken &&
    ts.isIdentifier(body.left.expression) && body.left.expression.text === option.parameters[0].name.text &&
    body.left.name.text === "manufacturerName" && ts.isStringLiteral(body.right),
    "unsupported Tuya announce predicate");
  return (manufacturer === body.right.text) === (body.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken);
}

export function fingerprintExposes(node, manufacturer, comparedManufacturers) {
  if (node && ts.isArrayLiteralExpression(node)) return node.elements.map(standaloneExpose);
  requireThat(manufacturer && node && ts.isArrowFunction(node) && node.parameters.length === 1 &&
    ts.isIdentifier(node.parameters[0].name) && !node.parameters[0].initializer &&
    !node.parameters[0].dotDotDotToken && !node.modifiers?.length, "unsupported dynamic Tuya exposes");
  const device = node.parameters[0].name.text;
  return items(node.body, "dynamic Tuya exposes").flatMap(entry => {
    if (!ts.isSpreadElement(entry)) return [standaloneExpose(entry)];
    const expression = ts.isParenthesizedExpression(entry.expression) ? entry.expression.expression : entry.expression;
    requireThat(ts.isConditionalExpression(expression), "unsupported dynamic Tuya expose spread");
    const {condition, whenTrue, whenFalse} = expression;
    requireThat(ts.isBinaryExpression(condition) &&
      condition.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken &&
      ts.isPropertyAccessExpression(condition.left) && ts.isIdentifier(condition.left.expression) &&
      condition.left.expression.text === device && condition.left.name.text === "manufacturerName" &&
      ts.isStringLiteral(condition.right), "unsupported Tuya expose predicate");
    const enabled = manufacturer === condition.right.text;
    comparedManufacturers?.add(condition.right.text);
    const inactive = items(enabled ? whenFalse : whenTrue, "inactive Tuya exposes").map(standaloneExpose);
    requireThat(inactive.every(expose=>!expose.writable), "inactive Tuya exposes must be read-only");
    return [
      ...items(enabled ? whenTrue : whenFalse, "active Tuya exposes").map(standaloneExpose),
      // The upstream datapoint converter can still publish the property even
      // where the fingerprint omits it from Exposes. Retain the state mapping.
      ...inactive.map(expose=>({...expose, place:"hidden"})),
    ];
  });
}

// legacy.tuya_air_quality uses different DP layouts for the same TS0601 model.
// Accept only the declared sensor presets. No GET, initialization or writes.
function airQualityFeatures(exposes, manufacturer, temperature) {
  const keeper = ["_TZE200_dwcarsat", "_TZE204_dwcarsat"].includes(manufacturer);
  const scaled = manufacturer === "_TZE200_ryfmq5rl";
  const alternate = keeper || scaled || manufacturer === "_TZE200_mja3fuja";
  const fields = new Map([
    ["e.temperature()", {...temperature, dp:18}],
    ["e.humidity()", {key:"humidity", label:"Humidity", dp:19, kind:number("%",10)}],
    ["e.co2()", {key:"co2", label:"CO2", dp:alternate ? 22 : 2, kind:number("ppm")}],
    ['e.voc().withUnit("ppb")', {key:"voc", label:"VOC", dp:21, kind:number("ppb",scaled ? 10 : 1)}],
    ['e.formaldehyd().withUnit("µg/m³")', {key:"formaldehyd", label:"Formaldehyde",
      dp:keeper ? 20 : alternate ? 2 : 22, kind:number("µg/m³",scaled ? 100 : 1)}],
  ]);
  // The preset advertises 999, but the converter discards only values above 1000.
  if (keeper) fields.set("e.pm25().withValueMin(0).withValueMax(999).withValueStep(1)", {
    key:"pm25", label:"PM2.5", dp:2, kind:{type:"transform", unit:"µg/m³", min:0, max:999, step:1,
      operations:[{op:"require_range", min:0, max:1000}]},
  });
  return items(exposes,"air quality exposes").map(node=>{
    const key=node.getText();
    const field=fields.get(key);
    requireThat(field && fields.delete(key), "unverified or duplicate air quality mapping: "+key);
    return {place:"card", ...field};
  });
}

function legacyEnvironmentSensor(definition, manufacturer, model) {
  const inbound = items(property(definition, "fromZigbee"), "legacy sensor converters");
  const converter = inbound[0]?.getText();
  const lightSensor = converter === "legacy.fromZigbee.tuya_illuminance_temperature_humidity_sensor";
  const batterySensor = converter === "legacy.fromZigbee.tuya_temperature_humidity_sensor";
  const airSensor = converter === "legacy.fromZigbee.tuya_air_quality";
  const luxSensor = converter === "legacy.fromZigbee.tuya_illuminance_sensor";
  const coSensor = converter === "legacy.fromZigbee.tuya_CO";
  if (inbound.length !== 1 || !(lightSensor || batterySensor || airSensor || luxSensor || coSensor)) return null;
  requireThat(manufacturer && items(property(definition, "toZigbee"), "legacy sensor writers").length === 0,
    "legacy environmental sensor requires a fingerprint and no writers");
  const fields = new Set(["fingerprint", "model", "vendor", "description", "exposes", "fromZigbee", "toZigbee"]);
  requireThat(definition.properties.every(entry => ts.isPropertyAssignment(entry) && fields.delete(entry.name.getText())),
    "legacy environmental sensor has additional behavior");
  const temperature = {key:"temperature", label:"Temperature", place:"card", dp:lightSensor ? 8 : 1,
    kind:lightSensor ? number("°C",10) : {type:"transform",unit:"°C",operations:[
      {op:"offset_above",threshold:0x2000,offset:-0xffff},
      {op:"scale",multiply:1,divide:10,offset:0},
    ]}};
  const humidity = {key:"humidity",label:"Humidity",place:"card",dp:lightSensor ? 9 : 2,kind:number("%")};
  const battery = {key:"battery",label:"Battery",place:"diagnostic",dp:lightSensor ? 3 : 4,kind:number("%")};
  const exposes = property(definition,"exposes");
  let features = [temperature,humidity,battery];
  if (airSensor) {
    features = airQualityFeatures(exposes, manufacturer, temperature);
  } else if (luxSensor) {
    const presets = items(exposes,"illuminance exposes");
    requireThat(presets.length===2 && call(presets[0],"e.illuminance") && call(presets[1],"e.brightness_state")
      && presets.every(node=>node.arguments.length===0), "unexpected brightness state exposes");
    features = [
      {key:"illuminance", label:"Illuminance", place:"card", dp:2, kind:number("lx")},
      {key:"brightness_state", label:"Brightness state", place:"card", dp:1,
        kind:enumeration("enum",["low","middle","high","strong"])},
    ];
  } else if (coSensor) {
    const presets = items(exposes,"CO exposes");
    const alarm = standaloneExpose(presets[0]);
    requireThat(presets.length===2 && alarm.key==="carbon_monoxide" && alarm.mqttOnOff && !alarm.writable
      && call(presets[1],"e.co") && presets[1].arguments.length===0, "unexpected CO exposes");
    features = [
      {key:alarm.key, label:alarm.label, description:alarm.description, place:"card", dp:1,
        mqtt_on_off:true, kind:{type:"binary",wire:"enum",on:0,off:1}},
      {key:"co", label:"CO", place:"card", dp:2, kind:number("ppm",100)},
    ];
  } else if (lightSensor) {
    requireThat(items(exposes,"legacy environmental exposes").map(node=>standaloneExpose(node).key).join() ===
      "temperature,humidity,illuminance,battery", "unexpected legacy light sensor exposes");
    features.push({key:"illuminance",label:"Illuminance",place:"card",dp:7,kind:number("lx")});
  } else if (batterySensor) {
    // The captured legacy branch exposes both interpretations of DP3 for this
    // fingerprint family. Other variants need a separate metadata contract.
    const body = exposes && ts.isArrowFunction(exposes) && exposes.body;
    requireThat(body && ts.isBlock(body) && body.statements.length === 3, "unknown legacy battery expose factory");
    const [setup,branch,result] = body.statements;
    const declaration = ts.isVariableStatement(setup) && setup.declarationList.declarations[0];
    const device = exposes.parameters[0]?.name.getText();
    const list = declaration && declaration.name.getText();
    function variants(node) {
      if (ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.BarBarToken)
        return [...variants(node.left), ...variants(node.right)];
      if (node.getText() === `!${device}`) return [];
      requireThat(ts.isBinaryExpression(node) && node.operatorToken.kind === ts.SyntaxKind.EqualsEqualsEqualsToken &&
        node.left.getText() === `${device}.manufacturerName`, "unknown legacy battery predicate");
      return [literal(node.right,"battery manufacturer")];
    }
    requireThat(declaration && setup.declarationList.declarations.length === 1 &&
      items(declaration.initializer,"legacy base exposes").map(node=>standaloneExpose(node).key).join() === "temperature,humidity,battery" &&
      ts.isIfStatement(branch) && !branch.elseStatement && ts.isBlock(branch.thenStatement) &&
      ts.isReturnStatement(result) && result.expression?.getText() === list,
    "unknown legacy battery expose factory");
    const added = branch.thenStatement.statements;
    requireThat(added.length === 2 && added.every(stmt=>ts.isExpressionStatement(stmt) && call(stmt.expression,`${list}.push`) && stmt.expression.arguments.length === 1) &&
      call(added[0].expression.arguments[0],"e.battery_low") && added[0].expression.arguments[0].arguments.length === 0,
    "unknown legacy battery exposes");
    const level = standaloneExpose(added[1].expression.arguments[0]);
    requireThat(level.key === "battery_level" && level.enumValues?.join() === "low,middle,high" && !level.writable &&
      variants(branch.expression).includes(manufacturer), "legacy sensor needs an unadvertised battery datapoint review");
    features.push({key:"battery_low",label:"Battery low",place:"diagnostic",dp:3,kind:{type:"binary",wire:"enum",on:0,off:1}},
      {key:"battery_level",label:level.label,place:"card",dp:3,description:level.description,kind:enumeration("enum",level.enumValues)});
  }
  return {model,manufacturer,name:displayName(definition,manufacturer,model),
    description:literal(property(definition,"description"),"description"),card:"sensor",legacy_tuya_sensor:true,features};
}

// Compare parsed syntax, including operators and literals, ignoring comments and layout.
function sameConfigure(node,body) {
  const expected=ts.createSourceFile("setup.ts",
    'const configure=async (device, coordinatorEndpoint) => { await tuya.configureMagicPacket(device, coordinatorEndpoint); '+body+' };',
    ts.ScriptTarget.Latest,true);
  function syntax(n) {
    const children=n.getChildren();
    return [n.kind, children.length ? children.map(syntax) : n.getText()];
  }
  return node && !expected.parseDiagnostics.length && JSON.stringify(syntax(node))===
    JSON.stringify(syntax(expected.statements[0].declarationList.declarations[0].initializer));
}

// Only evaluate the small, pure manufacturer predicates used by tuyaOnOff.
function manufacturerFlag(node,manufacturer,model) {
  if (node.kind===ts.SyntaxKind.TrueKeyword) return true;
  requireThat(ts.isArrowFunction(node) && !node.modifiers?.length && (node.parameters.length===1 || model && node.parameters.length===2) &&
    node.parameters.every(p=>ts.isIdentifier(p.name) && p.getText()===p.name.text),"unknown switch flag");
  const param=node.parameters[0].name.text;
  const modelParam=node.parameters[1]?.name.text;
  requireThat(modelParam!==param,"duplicate switch predicate parameter");
  function test(expr) {
    if (ts.isPrefixUnaryExpression(expr) && expr.operator===ts.SyntaxKind.ExclamationToken)
      return !test(expr.operand);
    if (ts.isBinaryExpression(expr)) {
      const op=expr.operatorToken.getText();
      if (op==="||" || op==="&&") {
        const left=test(expr.left),right=test(expr.right);
        return op==="||" ? left||right : left&&right;
      }
      if (expr.left.getText()===modelParam && ts.isStringLiteral(expr.right) && ["===","!=="].includes(op))
        return (op==="===")===(model===expr.right.text);
      if (expr.left.getText()===param && ts.isStringLiteral(expr.right) && ["===","!=="].includes(op))
        return (op==="===")===(manufacturer===expr.right.text);
    }
    if (ts.isCallExpression(expr) && ts.isPropertyAccessExpression(expr.expression) &&
        expr.expression.name.text==="includes" && expr.arguments.length===1 && expr.arguments[0].getText()===param) {
      const list=items(expr.expression.expression,"manufacturer list");
      requireThat(list.every(ts.isStringLiteral),"nonliteral manufacturer list");
      return list.some(n=>n.text===manufacturer);
    }
    throw new Error("unknown switch predicate");
  }
  return test(node.body);
}

function zclSwitch(definition,manufacturer,model) {
  const fields=new Set(["fingerprint","zigbeeModel","vendor","model","description","extend","endpoint","meta","configure","whiteLabel","version"]);
  requireThat(manufacturer && definition.properties.every(p=>ts.isPropertyAssignment(p) && fields.delete(p.name.getText())),
    "unexpected ZCL switch behavior");
  const extensions=items(property(definition,"extend"),"switch extensions");
  const [base,relay]=extensions;
  const registered=extensions.length===3 && call(extensions[2],"tuya.clusters.addTuyaCommonPrivateCluster") &&
    !extensions[2].arguments.length;
  requireThat((!property(definition,"version") || ts.isStringLiteral(property(definition,"version"))) &&
    (extensions.length===2 || registered) && call(base,"tuya.modernExtend.tuyaBase") && !base.arguments.length &&
    call(relay,"tuya.modernExtend.tuyaOnOff") && relay.arguments.length===1 && ts.isObjectLiteralExpression(relay.arguments[0]),
    "additional ZCL switch extensions");
  const flags=new Set(["onOffCountdown","indicatorMode","switchType","backlightModeOffOn","powerOutageMemory","powerOnBehavior2","inchingSwitch","endpoints"]);
  const opts={};
  for (const entry of relay.arguments[0].properties) {
    const key=entry.name?.getText();
    requireThat(ts.isPropertyAssignment(entry) && flags.delete(key),"unverified switch option "+key);
    opts[key]=key==="endpoints" ? items(entry.initializer,"channels").map(n=>literal(n,"channel")) :
      manufacturerFlag(entry.initializer,manufacturer,key==="inchingSwitch"?model:undefined);
  }
  requireThat(!opts.inchingSwitch && (!("inchingSwitch" in opts) || (opts.endpoints?.length??1)<=6) && !(opts.powerOutageMemory && opts.powerOnBehavior2),"additional switch functions");
  const channels=opts.endpoints??[""], single=!opts.endpoints;
  const endpoint=property(definition,"endpoint"),meta=property(definition,"meta");
  if (single) requireThat(!endpoint && !meta,"unexpected single relay mapping");
  else {
    requireThat(endpoint && ts.isArrowFunction(endpoint) && !endpoint.modifiers?.length && ts.isBlock(endpoint.body) &&
      endpoint.body.statements.length===1 && ts.isReturnStatement(endpoint.body.statements[0]),"unknown endpoint function");
    const map=endpoint.body.statements[0].expression;
    requireThat(channels.length>=2 && channels.length<=12 && map?.properties?.length===channels.length &&
      meta?.properties?.length===1 && property(meta,"multiEndpoint")?.kind===ts.SyntaxKind.TrueKeyword &&
      channels.every((ch,i)=>ch==="l"+(i+1) && property(map,ch)?.getText()===String(i+1)),"unverified relay mapping");
    requireThat(!opts.onOffCountdown || property(relay.arguments[0],"onOffCountdown").kind===ts.SyntaxKind.TrueKeyword,
      "ambiguous countdown endpoint");
  }
  const reporting=single ? sameConfigure(property(definition,"configure"),
    'const endpoint = device.getEndpoint(1); await reporting.bind(endpoint, coordinatorEndpoint, ["genOnOff"]); await reporting.onOff(endpoint);') : sameConfigure(property(definition,"configure"),
    'for (const endpoint of ['+channels.map((_,i)=>'device.getEndpoint('+(i+1)+')').join(',')+
    ']) { await reporting.bind(endpoint, coordinatorEndpoint, ["genOnOff"]); await reporting.onOff(endpoint); }');
  const startupRead=single && opts.indicatorMode===true && Object.keys(opts).length===1 &&
    sameConfigure(property(definition,"configure"),
      'const endpoint = device.getEndpoint(1); await endpoint.read<"genOnOff", tuya.TuyaGenOnOff>("genOnOff", ["onOff", "moesStartUpOnOff"]);');
  requireThat(startupRead || reporting || sameConfigure(property(definition,"configure"),channels.map((_,i)=>
    'await reporting.bind(device.getEndpoint('+(i+1)+'), coordinatorEndpoint, ["genOnOff"]);').join(" ")),"unexpected switch binding policy");
  const features=[];
  function config(key,label,cluster,attribute,values,endpoint=1) {
    features.push({key,label,place:"config",writable:true,kind:enumeration(undefined,values),zcl:{endpoint,cluster,attribute,data_type:0x30}});
  }
  if (opts.switchType) config("switch_type","Switch type",0xe001,0xd030,["toggle","state","momentary"]);
  if (opts.indicatorMode) config("indicator_mode","Indicator mode",6,0x8001,["off","off/on","on/off","on"]);
  if (opts.backlightModeOffOn) features.push({key:"backlight_mode",label:"Backlight mode",place:"config",writable:true,
    mqtt_on_off:true,kind:{type:"binary",on:1,off:0,strict:true},zcl:{endpoint:1,cluster:6,attribute:0x5000,data_type:0x30}});
  if (opts.powerOnBehavior2) channels.forEach((ch,i)=>config(single?"power_on_behavior":"power_on_behavior_"+ch,
    ("Power-on behavior "+ch).trim(),0xe001,0xd010,["off","on","previous"],i+1));
  // moesStartUpOnOff has one global GET/SET (EP1), but incoming reports
  // carry the sending channel. Never broadcast a setting to the other relays.
  if (opts.powerOutageMemory || !("powerOnBehavior2" in opts || "powerOutageMemory" in opts)) {
    const [key,label,last]=opts.powerOutageMemory ? ["power_outage_memory","Power outage memory","restore"] :
      ["power_on_behavior","Power-on behavior","previous"];
    const values=["off","on",last];
    config(key,label,6,0x8002,values);
    for (let i=1;i<channels.length;i++) features.push({key:key+"_"+channels[i],label:label+" "+channels[i],
      place:"diagnostic",writable:false,kind:enumeration(undefined,values),
      zcl:{endpoint:i+1,cluster:6,attribute:0x8002,data_type:0x30,report_only:true}});
  }
  const bank=single ? {type:"on_off"} : {type:"relay_bank",endpoints:Object.fromEntries(channels.map((ch,i)=>[ch,i+1]))};
  return {model,manufacturer,vendor:"Tuya",name:displayName(definition,manufacturer,model),
    description:literal(property(definition,"description"),"description"),card:"outlet",tuya_time_since_2000:false,
    tuya_switch_channels:channels.length,features,
    ...(startupRead && {tuya_startup_read:true}),
    // The predicate gates SET. Inbound messages also require the private
    // cluster registration to resolve the attribute name in herdsman.
    ...(registered && "inchingSwitch" in opts && {tuya_inching_reports:true}),
    ...(opts.onOffCountdown && ts.isArrowFunction(property(relay.arguments[0],"onOffCountdown")) && {countdown_state_set:true}),extends:[{...bank,...(reporting && {report:{min:0,max:3600,change:0}}),...(opts.onOffCountdown && {tuya_countdown:true})}]};
}

function sceneSwitch(definition,manufacturer,model) {
  const fields=new Set(["fingerprint","vendor","model","description","fromZigbee","exposes","extend","endpoint","meta","configure","whiteLabel"]);
  requireThat(model==="TS0726" && manufacturer && definition.properties.every(p=>
    ts.isPropertyAssignment(p) && fields.delete(p.name.getText())), "unexpected scene switch behavior");
  const extensions=items(property(definition,"extend"),"scene extensions");
  const [base,relay]=extensions;
  requireThat((extensions.length===2 || extensions.length===3) && call(base,"tuya.modernExtend.tuyaBase") && !base.arguments.length &&
    call(relay,"tuya.modernExtend.tuyaOnOff") && relay.arguments.length===1,"additional scene switch extensions");
  const options=relay.arguments[0];
  const flags=["switchMode","powerOnBehavior2","backlightModeOffOn"];
  const countdown=!!property(options,"onOffCountdown");
  if (countdown) flags.push("onOffCountdown","indicatorModeNoneRelayPos");
  const inching=property(options,"inchingSwitch");
  if (inching) {
    const predicate=ts.isArrowFunction(inching) && inching.body;
    requireThat(countdown && extensions.length===3 && call(extensions[2],"tuya.clusters.addTuyaCommonPrivateCluster")
      && !extensions[2].arguments.length && !inching.modifiers?.length && inching.parameters.length===1
      && ts.isIdentifier(inching.parameters[0].name) && inching.parameters[0].getText()===inching.parameters[0].name.text
      && ts.isBinaryExpression(predicate) && predicate.operatorToken.kind===ts.SyntaxKind.EqualsEqualsEqualsToken
      && predicate.left.getText()===inching.parameters[0].name.text && ts.isStringLiteral(predicate.right)
      && predicate.right.text!==manufacturer,"unsupported inching switch behavior");
  } else requireThat(extensions.length===2,"unexpected private cluster");
  const single=!property(options,"endpoints");
  requireThat(options.properties?.length===flags.length+Number(!single)+Number(!!inching) &&
    flags.every(k=>property(options,k)?.kind===ts.SyntaxKind.TrueKeyword), "scene switch needs additional relay options");
  const channels=single ? [""] : items(property(options,"endpoints"),"switch channels").map(n=>literal(n,"channel"));
  const exposes=items(property(definition,"exposes"),"scene actions");
  requireThat(exposes.length===1 && call(exposes[0],"e.action") && exposes[0].arguments.length===1,"unexpected scene actions");
  const scenes=items(exposes[0].arguments[0],"scene labels");
  const meta=property(definition,"meta");
  const endpoint=property(definition,"endpoint");
  const bindings=endpoint && ts.isArrowFunction(endpoint) && ts.isParenthesizedExpression(endpoint.body) ? endpoint.body.expression :
    endpoint && ts.isArrowFunction(endpoint) && ts.isBlock(endpoint.body) &&
    endpoint.body.statements.length===1 && ts.isReturnStatement(endpoint.body.statements[0]) &&
    endpoint.body.statements[0].expression;
  if (single) requireThat(countdown && !meta && !endpoint && scenes.length===1 &&
    literal(scenes[0],"scene label")==="scene_1","unexpected single switch topology");
  else requireThat(channels.length>0 && channels.length<=scenes.length && scenes.length<=12 &&
    channels.every((name,i)=>name==="l"+(i+1)) && meta?.properties?.length===1 &&
    property(meta,"multiEndpoint")?.kind===ts.SyntaxKind.TrueKeyword && bindings?.properties?.length===scenes.length &&
    scenes.every((node,i)=>literal(node,"scene label")==="scene_"+(i+1) &&
      property(bindings,"l"+(i+1))?.getText()===String(i+1)), "unexpected scene endpoints");
  const ids=scenes.map((_,i)=>i+1);
  requireThat(sameConfigure(property(definition,"configure"),single ?
    'await reporting.bind(device.getEndpoint(1), coordinatorEndpoint, ["genOnOff"]);' :
    'for (const ep of ['+ids.join(",")+']) { await reporting.bind(device.getEndpoint(ep), coordinatorEndpoint, ["genOnOff"]); }'),
    "unexpected scene binding policy");
  const features=[{key:"backlight_mode",label:"Backlight mode",place:"config",writable:true,mqtt_on_off:true,
    kind:{type:"binary",on:1,off:0,strict:true},zcl:{endpoint:1,cluster:6,attribute:0x5000,data_type:0x30}}];
  if (countdown) features.push({key:"indicator_mode",label:"Indicator mode",place:"config",writable:true,
    kind:enumeration(undefined,["none","relay","pos"]),zcl:{endpoint:1,cluster:6,attribute:0x8001,data_type:0x30}});
  for (const [i,ch] of channels.entries()) {
    for (const [key,label,attr,values] of [
      ["power_on_behavior","Power-on behavior",0xd010,["off","on","previous"]],
      ["switch_mode","Switch mode",0xd020,["switch","scene"]],
    ]) features.push({key:single?key:key+"_"+ch,label:single?label:label+" "+ch,place:"config",writable:true,kind:enumeration(undefined,values),
      zcl:{endpoint:i+1,cluster:0xe001,attribute:attr,data_type:0x30}});
  }
  return {model,manufacturer,vendor:"Tuya",name:displayName(definition,manufacturer,model),
    description:literal(property(definition,"description"),"description"),card:"outlet",tuya_time_since_2000:false,features,
    ...(inching && {tuya_inching_reports:true}),
    extends:[single ? {type:"on_off",tuya_countdown:true} : {type:"relay_bank",...(countdown && {tuya_countdown:true}),endpoints:Object.fromEntries(channels.map((name,i)=>[name,i+1]))},
      {type:"remote_on_off",commands:["tuya_scene"],bind:true,endpoints:Object.fromEntries(ids.map(id=>[String(id),id]))}]};
}

// Legacy switches route every channel over EP1. Their genOnOff bindings
// are independent of the DP destination. Reject any unreviewed setup code.
function legacyRelay(definition,manufacturer,model) {
  const fields=new Set(["model","vendor","description","fingerprint","zigbeeModel","whiteLabel",
    "fromZigbee","toZigbee","meta","endpoint","configure","exposes"]);
  requireThat(model==="TS0601" && manufacturer && definition.properties.every(entry=>
    ts.isPropertyAssignment(entry) && fields.delete(entry.name.getText())), "legacy relay requires an exact fingerprint and known fields");
  const writers=items(property(definition,"toZigbee"),"legacy relay writers");
  requireThat(writers.length===1 && writers[0].getText()==="legacy.toZigbee.tuya_switch_state","unknown legacy relay writer");
  const switches=items(property(definition,"exposes"),"legacy switches");
  const count=switches.length;
  requireThat(count>=1 && count<=4,"unsupported legacy switch count");
  const meta=property(definition,"meta");
  const endpoint=property(definition,"endpoint");
  const map=endpoint && sharedRelayEndpoint(endpoint);
  requireThat(count===1 ? !meta && !map : map?.endpoint===1 && map.channels.size===count &&
    meta?.properties?.length===1 && property(meta,"multiEndpoint")?.kind===ts.SyntaxKind.TrueKeyword,
    "unexpected legacy relay routing");
  const features=switches.map((node,index)=>{
    const dp=index+1;
    requireThat(ts.isCallExpression(node) && ts.isPropertyAccessExpression(node.expression) &&
      node.expression.name.text==="setAccess" && node.arguments.length===2 &&
      literal(node.arguments[0],"relay state")==="state" && node.arguments[1].getText()==="ea.STATE_SET",
      "unexpected legacy switch access");
    const base=node.expression.expression;
    if (map) {
      requireThat(literal(switchEndpoint(base),"relay endpoint")==="l"+dp && map.channels.has("l"+dp),
        "invalid legacy relay channel");
    } else requireThat(call(base,"e.switch") && !base.arguments.length,"invalid single switch");
    return {key:map?"state_l"+dp:"on",label:map?"Relay "+dp:"State",dp,place:"card",writable:true,
      kind:{type:"binary",wire:"bool",on:1,off:0}};
  });
  const bind=ep=>'await reporting.bind(device.getEndpoint('+ep+'), coordinatorEndpoint, ["genOnOff"]);';
  const setup=count===2 ?
    'for (const endpoint of [device.getEndpoint(1), device.getEndpoint(2)]) { if (endpoint?.supportsInputCluster("genOnOff")) await reporting.bind(endpoint, coordinatorEndpoint, ["genOnOff"]); }' :
    bind(1)+(count===3 ? bind(2) : count===4 ? [2,3,4].map(ep=>'if (device.getEndpoint('+ep+')) '+bind(ep)).join(" ") : "");
  requireThat(sameConfigure(property(definition,"configure"),setup),
    "unverified legacy relay configure");
  return {model,manufacturer,name:displayName(definition,manufacturer,model),
    description:literal(property(definition,"description"),"description"),card:"outlet",tuya_endpoint:1,
    legacy_tuya_relay:true,...(count===1 && {tuya_state_report_only:true}),features};
}

function convert(definition, manufacturer, zigbeeModel, {generated=false}={}) {
  if (!property(definition,"fromZigbee") && property(definition,"configure") &&
      property(definition,"extend")?.elements?.some(e=>call(e,"tuya.modernExtend.tuyaOnOff")))
    return zclSwitch(definition,manufacturer,zigbeeModel);
  if (property(definition,"fromZigbee")) {
    const from = property(definition,"fromZigbee");
    if (ts.isArrayLiteralExpression(from) && from.elements.length===1 && from.elements[0].getText()==="fzLocal.TS0726_action")
      return sceneSwitch(definition,manufacturer,zigbeeModel);
    if (ts.isArrayLiteralExpression(from) && from.elements.length===1 &&
        from.elements[0].getText()==="legacy.fromZigbee.tuya_switch")
      return legacyRelay(definition,manufacturer,zigbeeModel);
    const legacy = legacyEnvironmentSensor(definition, manufacturer, zigbeeModel);
    if (legacy) return legacy;
  }
  const allowed = new Set(["fingerprint", "zigbeeModel", "model", "vendor", "description", "whiteLabel", "extend", "exposes", "meta", "ota", "endpoint", "version"]);
  for (const entry of definition.properties) {
    const key = entry.name?.getText();
    requireThat(ts.isPropertyAssignment(entry) && allowed.delete(key), `unsupported or duplicate definition field ${key}`);
  }
  const revision = property(definition, "version");
  requireThat(!revision || ts.isStringLiteral(revision) && /^\d+\.\d+\.\d+$/.test(revision.text),
    "dynamic Tuya definition version");
  const aliases = property(definition, "zigbeeModel");
  if (aliases) {
    items(aliases, "zigbeeModel").forEach(node => literal(node, "Zigbee model alias"));
    // Keep Tuya DP profiles specific to one manufacturer. A model-only
    // alias has no manufacturer constraint to protect its writable DPs.
    requireThat(manufacturer != null, "Tuya datapoint alias requires an exact fingerprint");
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
      (["dp", "queryOnConfigure"].includes(name) && arg.initializer.kind === ts.SyntaxKind.TrueKeyword)
      || name === "queryOnDeviceAnnounce"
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
    if (name?.kind === ts.SyntaxKind.NullKeyword && converter?.kind === ts.SyntaxKind.NullKeyword) {
      requireThat(id && ts.isNumericLiteral(id) && extra.length === 0, "invalid ignored datapoint");
      const dp = Number(id.text);
      requireThat(Number.isInteger(dp) && dp >= 0 && dp <= 255 && !ids.has(dp),
        "invalid or duplicate ignored datapoint");
      // Z2M intentionally ignores entries with neither a name nor a converter.
      // Reserve the ID so an ignored entry cannot hide a real converter.
      ids.add(dp);
      continue;
    }
    const key = literal(name, "datapoint name");
    requireThat(id && ts.isNumericLiteral(id) && converter && extra.length === 0, `unsupported datapoint ${key}`);
    const dp = Number(id.text);
    requireThat(Number.isInteger(dp) && dp >= 0 && dp <= 255 && !ids.has(dp) && !datapoints.has(key), `invalid or duplicate datapoint ${key}`);
    ids.add(dp);
    datapoints.set(key, { dp, converter });
  }
  const exposesNode = property(definition, "exposes");
  const profileExposes = relays ? relayExposes(items(exposesNode, "relay exposes"), relays.channels)
    : fingerprintExposes(exposesNode, manufacturer);
  const legacyRadar = manufacturer === "_TZE284_gnpflcoq";
  const features = profileExposes.map((spec) => {
    const expose = {...spec, generated:generated && !legacyRadar};
    const dp = datapoints.get(expose.key);
    requireThat(dp, `missing datapoint for ${expose.key}`);
    datapoints.delete(expose.key);
    const prefix = "tuya.valueConverter.";
    const expression = dp.converter.getText();
    const converter = expression.slice(prefix.length);
    const lookup = call(dp.converter, "tuya.valueConverterBasic.lookup");
    const scaling = ts.isCallExpression(dp.converter) && scalingCalls.has(dp.converter.expression.getText());
    requireThat(lookup || scaling || (expression.startsWith(prefix) && Object.hasOwn(converters, converter)), `unsupported conversion ${expression}`);
    const kind = lookup ? literalLookup(expose, dp.converter)
      : scaling ? parameterizedConverter(expose, dp.converter) : converters[converter](expose);
    // This variant reports its presence flag as a Tuya enum byte.
    if (manufacturer === "_TZE284_gnpflcoq" && expose.key === "presence" && expression === "tuya.valueConverter.trueFalse0")
      kind.wire = "enum";
    return {
      key: expose.localKey ?? expose.key,
      label: expose.label,
      dp: dp.dp,
      place: expose.place ?? "card",
      ...(expose.writable ? { writable: true } : {}),
      ...(expose.description !== undefined ? { description: expose.description } : {}),
      ...(expose.mqttOnOff ? { mqtt_on_off: true } : {}),
      ...(expose.presets ? { presets: expose.presets } : {}),
      kind,
    };
  });
  requireThat(datapoints.size === 0, `unhandled datapoints: ${[...datapoints.keys()].join(", ")}`);

  // Keep the presentation of the original two user-facing profiles during
  // migration. Their datapoint mappings and write limits come from upstream.
  const legacySensor = manufacturer === "_TZE200_ysm4dsb1";
  if (legacySensor || legacyRadar) {
    const descriptions = {
      temperature:"Measured temperature", humidity:"Measured relative humidity",
      battery:"Remaining battery", temperature_unit:"Unit shown on the device",
      temperature_calibration:"Offset applied to the temperature reading",
      humidity_calibration:"Offset applied to the relative humidity reading",
      presence:"Whether presence is detected", illuminance:"Measured illuminance",
      fading_time:"Delay before reporting vacant",
    };
    for (const feature of features) {
      if (descriptions[feature.key]) feature.description = descriptions[feature.key];
      if (feature.key === "battery") feature.place = "card";
      if (feature.key === "sensitivity") feature.label = "Radar sensitivity";
      if (feature.key === "fading_time") feature.label = "Vacant delay";
      if (feature.kind.divisor === 1) delete feature.kind.divisor;
    }
    const order = legacySensor
      ? ["temperature","humidity","battery","temperature_unit","temperature_calibration","humidity_calibration"]
      : ["presence","battery","temperature","humidity","sensitivity","illuminance","fading_time"];
    const rank = key => order.includes(key) ? order.indexOf(key) : order.length;
    features.sort((a,b)=>rank(a.key)-rank(b.key));
  }
  const queryOnAnnounce = announceQuery(property(config, "queryOnDeviceAnnounce"), manufacturer);
  return {
    model: zigbeeModel,
    manufacturer,
    name: displayName(definition, manufacturer, zigbeeModel),
    description: literal(property(definition, "description"), "description"),
    card: relays || features.some((feature) => feature.key === "on") ? "outlet" : "sensor",
    ...(relays ? { tuya_endpoint: relays.endpoint } : {}),
    ...(profileExposes.some(expose=>expose.reportOnlyState) ? { tuya_state_report_only: true } : {}),
    ...(property(config, "timeStart")?.text === "1970" ? { tuya_time_since_2000: false } : {}),
    ...(queryOnAnnounce ? { query_on_announce: true } : {}),
    features,
  };
}

export { ts, convert as convertTuyaDefinition };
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
