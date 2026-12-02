import { execFileSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { dirname, join, resolve } from "node:path";

export function openReference(packagePath, upstreamPath) {
  const upstream = resolve(upstreamPath);
  const require = createRequire(join(upstream, "package.json"));
  const catalog = readFileSync(packagePath);
  if (catalog.subarray(0, 8).toString() !== "ZHUBPC01") throw new Error("Invalid ZPC signature");
  const metadata = JSON.parse(catalog.subarray(16, 16 + catalog.readUInt32LE(12)).toString());
  const git = ["-C", upstream];
  const commit = execFileSync("git", [...git, "rev-parse", "HEAD"], {encoding:"utf8"}).trim();
  const dirty = execFileSync("git", [...git, "status", "--porcelain", "--untracked-files=no"], {encoding:"utf8"}).trim();
  const built = JSON.parse(readFileSync(join(upstream, "dist/zhub-reference.json"), "utf8"));
  const provenance = {commit, converter:require("./package.json").version, herdsman:require("zigbee-herdsman/package.json").version};
  if (commit !== metadata.source_commit || dirty || built.commit !== commit)
    throw new Error("Zigbee2MQTT reference and catalog must use the same clean upstream commit");
  if (built.converter !== provenance.converter || built.herdsman !== provenance.herdsman)
    throw new Error("Zigbee2MQTT reference dependencies changed after the build");
  const herdsman = dirname(require.resolve("zigbee-herdsman"));
  const {Device} = require(join(herdsman,"controller/model/device.js"));
  const {Endpoint} = require(join(herdsman,"controller/model/endpoint.js"));
  return {upstream, require, metadata, provenance, reference:require("./dist/index.js"),
    count:catalog.readUInt32LE(8), Zcl:require("zigbee-herdsman").Zcl, addCustomCluster:Device.prototype.addCustomCluster,
    readManufacturerCode(cluster, attributes, options) {
      const defaults = Endpoint.prototype.getOptionsWithDefaults(options,true,0,cluster.manufacturerCode);
      return Endpoint.prototype.ensureManufacturerCodeIsUniqueAndGet(cluster,attributes,defaults.manufacturerCode,"read");
    }};
}

export function createDevice(fixture, topology, hooks = {}, customClusters = {}) {
  const endpoints = topology.map(record => ({
    constructor:{name:"Endpoint"}, ID:record.id, profileID:record.profile, deviceID:record.device_id,
    inputClusters:record.in_clusters, outputClusters:record.out_clusters,
    getDevice:() => device,
    ...hooks,
  }));
  const device = {
    ieeeAddr:"0x00124b0000000001", modelID:fixture.model, manufacturerName:fixture.manufacturer ?? undefined,
    manufacturerID:fixture.manufacturerId, softwareBuildID:fixture.firmware, type:fixture.deviceType ?? "Router",
    powerSource:fixture.deviceType === "EndDevice" ? "Battery" : "Mains (single phase)",
    endpoints, getEndpoint:id => endpoints.find(ep=>ep.ID === id), save() {},
    customClusters, _customClusters:customClusters, genBasic:{swBuildId:fixture.firmware}, meta:{},
  };
  return device;
}

export const fingerprint = ({model,manufacturer}) => JSON.stringify([model, manufacturer ?? null]);
