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
