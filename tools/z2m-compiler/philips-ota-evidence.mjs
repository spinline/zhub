// Offline evidence audit. No firmware is sent to a device.
import {createHash} from "node:crypto";
import {readFileSync,writeFileSync} from "node:fs";
import {createRequire} from "node:module";
import {dirname,join,resolve} from "node:path";
import {fileURLToPath} from "node:url";

const SIGNIFY = 0x100b;
const MAGIC = Buffer.from([0x1e,0xf1,0xee,0x0b]);
const digest = (algorithm,bytes)=>createHash(algorithm).update(bytes).digest("hex");

export function verifyFirmware(entry, bytes, parseImage) {
  if (digest("sha512",bytes)!==entry.sha512) throw new Error("SHA-512 mismatch");
  const offset=bytes.subarray(0,8192).indexOf(MAGIC);
  if (offset<0) throw new Error("Zigbee OTA header missing");
  const {header}=parseImage(bytes.subarray(offset));
  for (const key of ["manufacturerCode","imageType","fileVersion"]) {
    if (entry[key]!==header[key]) throw new Error(`Index and firmware disagree on ${key}`);
  }
  if (![bytes.length,header.totalImageSize].includes(entry.fileSize))
    throw new Error("Index and firmware disagree on size");
  return {version:header.fileVersion,manufacturer_code:header.manufacturerCode,image_type:header.imageType,
    minimum_hardware:header.minimumHardwareVersion ?? null,maximum_hardware:header.maximumHardwareVersion ?? null,
    device_specific:Boolean(header.upgradeFileDestination)};
}

function imageEvidence(entry, firmware) {
  return {url:entry.url,sha512:entry.sha512,manufacturer_code:entry.manufacturerCode,image_type:entry.imageType,
    offered_version:entry.fileVersion,minimum_installed:entry.minFileVersion ?? null,maximum_installed:entry.maxFileVersion ?? null,
    index_minimum_hardware:entry.hardwareVersionMin ?? null,index_maximum_hardware:entry.hardwareVersionMax ?? null,
    header:firmware.header,header_error:firmware.error};
}

function observedQuery(record) {
  if (typeof record.source!=="string" || !record.source.trim() || !/^(?:00[0-9a-f]{16}|01[0-9a-f]{20})$/i.test(record.query_body ?? "")) return null;
  const bytes=Buffer.from(record.query_body,"hex");
  return {source:record.source,manufacturer:record.manufacturer ?? null,manufacturer_code:bytes.readUInt16LE(1),image_type:bytes.readUInt16LE(3),
    installed_version:bytes.readUInt32LE(5),hardware:bytes[0]===1 ? bytes.readUInt16LE(9) : null};
}

export function auditPhilipsOta(profiles,index,firmware,pairedDevices,queries=[]) {
  const images=index.filter(entry=>entry.manufacturerCode===SIGNIFY);
  const byUrl=new Map(images.map(entry=>[entry.url,entry]));
  const rows=[];
  for (const profile of profiles.filter(row=>row.vendor==="Philips" && row.converters?.ota)) {
    const sameModel=images.filter(image=>image.modelId===profile.model &&
      (!image.manufacturerName || image.manufacturerName.includes(profile.manufacturer)));
    const observations=pairedDevices.filter(device=>device.model===profile.model &&
      (!profile.manufacturer || device.manufacturer===profile.manufacturer));
    const offers=new Map();
    for (const device of observations) {
      const state=device.state?.update;
      const entry=byUrl.get(state?.source);
      const installed=state?.installed_version;
      if (!entry || state.update_available!==true || entry.fileVersion!==state.latest_version ||
          installed!==device.ota_file_version || !Number.isInteger(installed) || installed>=entry.fileVersion ||
          (entry.modelId && entry.modelId!==device.model) ||
          (entry.manufacturerName && !entry.manufacturerName.includes(device.manufacturer)) ||
          installed<(entry.minFileVersion ?? 0) || installed>(entry.maxFileVersion ?? 0xffffffff)) continue;
      const proof=imageEvidence(entry,firmware.get(entry.sha512));
      const hardwareRequired=proof.index_minimum_hardware!=null || proof.index_maximum_hardware!=null ||
        proof.header?.minimum_hardware!=null || proof.header?.maximum_hardware!=null || proof.header?.device_specific;
      offers.set(JSON.stringify([entry.url,installed]),{...proof,installed_version:installed,
        status:proof.header && !hardwareRequired ? "observed_offer_header_verified" : "observed_offer_incomplete"});
    }
    const direct=queries.filter(record=>record.model===profile.model &&
      (!profile.manufacturer || record.manufacturer===profile.manufacturer)).map(observedQuery).filter(Boolean);
    const queryEvidence=direct.map(query=>{
      const verifiedInstalled=images.filter(image=>image.manufacturerCode===query.manufacturer_code &&
        image.imageType===query.image_type && image.fileVersion===query.installed_version &&
        (!image.modelId || image.modelId===profile.model) &&
        (!image.manufacturerName || image.manufacturerName.includes(query.manufacturer)))
        .map(image=>imageEvidence(image,firmware.get(image.sha512))).filter(image=>{
          if (!image.header || image.header.device_specific) return false;
          const bounds=[[image.index_minimum_hardware,image.index_maximum_hardware],
            [image.header.minimum_hardware,image.header.maximum_hardware]];
          return bounds.every(([min,max])=>(min==null && max==null) ||
            (query.hardware!=null && query.hardware>=(min??0) && query.hardware<=(max??65535)));
        });
      return {...query,verified_installed_images:verifiedInstalled};
    });
    rows.push({model:profile.model,manufacturer:profile.manufacturer,paired_records:observations.length,
      index_model_entries:sameModel.map(entry=>imageEvidence(entry,firmware.get(entry.sha512))),
      observed_offers:[...offers.values()],
      device_queries:queryEvidence,
      status:queryEvidence.some(query=>query.verified_installed_images.length) ? "observed_identity_header_verified" : "device_query_unverified"});
  }
  return rows;
}

if (process.argv[1] && resolve(process.argv[1])===fileURLToPath(import.meta.url)) {
  const [parity,indexFile,revision,imageDir,backup,upstream,output,queryFile]=process.argv.slice(2);
  if (!output || !/^[a-f0-9]{40}$/.test(revision))
    throw new Error("Usage: philips-ota-evidence.mjs <parity.json> <official index.json> <index commit> <SHA-512 named image directory> <local Zhub state.json or -> <upstream checkout> <output.json> [query capture JSON array]");
  const read=file=>JSON.parse(readFileSync(file,"utf8"));
  const {profiles,provenance}=read(parity);
  const require=createRequire(join(resolve(upstream),"package.json"));
  const {parseOtaImage}=require(join(dirname(require.resolve("zigbee-herdsman")),"controller/helpers/ota.js"));
  if (require("zigbee-herdsman/package.json").version!==provenance.herdsman)
    throw new Error("Zigbee Herdsman version differs from parity report");
  const indexBytes=readFileSync(indexFile);
  const index=JSON.parse(indexBytes);
  const firmware=new Map();
  for (const entry of index.filter(row=>row.manufacturerCode===SIGNIFY)) {
    try {
      if (!/^[a-f0-9]{128}$/.test(entry.sha512)) throw new Error("Invalid index SHA-512");
      const bytes=readFileSync(join(imageDir,entry.sha512));
      firmware.set(entry.sha512,{header:verifyFirmware(entry,bytes,parseOtaImage)});
    } catch (error) {
      firmware.set(entry.sha512,{header:null,error:error.code==="ENOENT" ? "Firmware not downloaded" : error.message});
    }
  }
  const devices=backup==="-" ? [] : Object.values(read(backup).devices ?? {});
  // Query capture rows contain model, manufacturer, a source citation, and
  // the raw Query Next Image command body in hex, without the ZCL header.
  const queries=queryFile ? read(queryFile) : [];
  const rows=auditPhilipsOta(profiles,index,firmware,devices,queries);
  const bundled=read(fileURLToPath(new URL("../../profiles/philips.json",import.meta.url))).profiles
    .filter(profile=>!rows.some(row=>row.model===profile.model && row.manufacturer===(profile.manufacturer??null)))
    .map(profile=>({...profile,manufacturer:profile.manufacturer??null,converters:{ota:true}}));
  const bundledRows=auditPhilipsOta(bundled,index,firmware,devices,queries).filter(row=>row.paired_records || row.device_queries.length);
  const images=index.filter(row=>row.manufacturerCode===SIGNIFY)
    .map(entry=>imageEvidence(entry,firmware.get(entry.sha512)));
  const summary={profiles:rows.length,images:images.length,verified_headers:images.filter(row=>row.header).length,
    model_named_rows:index.filter(entry=>entry.manufacturerCode===SIGNIFY&&entry.modelId).length,
    profiles_with_saved_records:rows.filter(row=>row.paired_records).length,
    profiles_with_header_verified_offer:rows.filter(row=>row.observed_offers.some(offer=>offer.status==="observed_offer_header_verified")).length};
  writeFileSync(output,JSON.stringify({index_revision:revision,index_sha256:digest("sha256",indexBytes),
    herdsman:provenance.herdsman,summary,images,profiles:rows,bundled_observations:bundledRows},null,2)+"\n");
  console.log(summary);
}
