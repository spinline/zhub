import assert from "node:assert/strict";
import {execFileSync} from "node:child_process";
import {readFileSync,writeFileSync} from "node:fs";
import {join} from "node:path";
import {createDevice} from "./reference-context.mjs";

// All events in the pinned OnEvent union, including the three interview phases.
// Only the upstream registration closure qualifies; sampling a conditional
// custom handler on a synthetic device would not prove equivalence.
export async function philipsLifecycle(raw, mapped, registration, device, Zcl, native) {
  const operations = [];
  const handlers = [raw?.onEvent,...(raw?.extend ?? []).flatMap(e=>e.onEvent ?? [])].filter(Boolean);
  if (!handlers.length || handlers.some(fn=>fn.toString()!==registration.toString()))
    return {verified:false,reason:"Additional or unresolved lifecycle handler"};
  try {
    const start = [];
    device.addCustomCluster = (name,cluster)=>start.push([name,cluster]);
    for (const [type,status] of [["start"],["deviceJoined"],["deviceAnnounce"],["deviceNetworkAddressChanged"],
      ["deviceOptionsChanged"],...["started","successful","failed"].map(s=>["deviceInterview",s]),["stop"]]) {
      start.length=0;
      const data = type==="stop" ? {ieeeAddr:device.ieeeAddr} : {device,state:{},options:{},
        deviceExposesChanged(){throw new Error("Unexpected expose update");},status,from:{},to:{}};
      await mapped.onEvent({type,data});
      if (type!=="start") assert.equal(start.length,0);
      else {
        assert.equal(start.length,handlers.length);
        for (const [name,cluster] of start) {
          assert.equal(cluster.name,name);
          assert.equal(cluster.manufacturerCode,native.philips_manufacturer);
          const wire = (kind,cmd,payload)=>[...Zcl.Frame.create(kind,0,false,cluster.manufacturerCode,7,
            cmd,cluster,payload,{}).toBuffer()];
          assert.deepEqual(Object.keys(cluster.commandsResponse),[]);
          if (name==="manuSpecificPhilips2") {
            assert.equal(cluster.ID,native.philips_effect_cluster);
            assert.deepEqual(Object.keys(cluster.commands),["multiColor"]);
            assert.deepEqual(Object.keys(cluster.attributes),["state"]);
            const attr=cluster.attributes.state;
            assert.equal(attr.write,true);
            assert.deepEqual(wire(0,"read",[{attrId:attr.ID}]),native.hue_state_read);
            assert.deepEqual(wire(0,"write",[{attrId:attr.ID,dataType:attr.type,attrData:Buffer.from([0x5a,0x81])}]),native.hue_state_write);
            assert.deepEqual(wire(1,"multiColor",{data:Buffer.from(native.hue_multi_payload)}),native.hue_multi);
          } else if (name==="manuSpecificPhilips3") {
            assert.equal(cluster.ID,0xfc01);
            assert.deepEqual(Object.keys(cluster.attributes),[]);
            const commands=["command1","command2","command3","command4","command7"];
            assert.deepEqual(Object.keys(cluster.commands).sort(),commands);
            commands.forEach((cmd,i)=>assert.deepEqual(wire(1,cmd,{data:Buffer.from([0x5a,0x81])}),native.hue_raw_commands[i]));
          } else throw new Error("Unverified cluster "+name);
          operations.push(name);
        }
      }
    }
    return {verified:true,events:9,registered:operations};
  } catch (error) { return {verified:false,reason:error.message,registered:operations}; }
}

// Selection metadata from the public zigbee-OTA index. The aliases are
// required because other devices reuse the same Telink manufacturer/image IDs.
const tuyaSoilImage = {
  manufacturerCode:4417,imageType:54179,fileVersion:77,fileSize:232066,modelId:"TS0601",
  manufacturerName:["_TZE200_2se8efxh","_TZE284_2se8efxh","_TZE204_z7a2jmyy","_TZE284_z7a2jmyy"],
  url:"https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/Tuya/1715138033-tk_common_link_lp_OTA_1.0.13.bin",
  sha512:"7dd8428ae9391ac653aaaf7fd93217479bbf55566e29e0afcdf2726150e583e98ba428f6c98f72f1188496f0d5d3212546596ef5c06e9ddb8c5736413d7f6fbe",
};
const tuyaIndexSource="https://github.com/Koenkk/zigbee-OTA/blob/master/index.json";

// Exercise the actual index selectors with the model and policy of each
// resolved definition. Queries are simulated. The Tuya selection fixture
// carries real index metadata, without reading or installing the real image.
export async function compareOtaPolicies(rows, work, Device, protocolByVendor, manufacturers) {
  const index=Object.values(manufacturers).map(manufacturerCode=>({
    manufacturerCode,imageType:0x114,fileVersion:100,fileSize:100,hardwareVersionMin:2,hardwareVersionMax:4,
    url:`https://raw.githubusercontent.com/Koenkk/zigbee-OTA/master/images/audit/${manufacturerCode}.ota`,
    sha512:"12".repeat(64),
  }));
  index.push(tuyaSoilImage);
  const file=join(work,"ota-index.json");
  writeFileSync(file,JSON.stringify(index));
  const inputs=[], expected=[];
  const active=[];
  for (const {row,mapped,native} of rows) {
    const isTuya=row.vendor==="Tuya";
    const code=isTuya ? tuyaSoilImage.manufacturerCode : manufacturers[row.vendor];
    const type=tuyaSoilImage.imageType;
    const version=tuyaSoilImage.fileVersion;
    const publicIdentity=isTuya && row.model===tuyaSoilImage.modelId &&
      tuyaSoilImage.manufacturerName.includes(row.manufacturer);
    const variants=isTuya ? [
      ["older",code,type,version-1],["installed",code,type,version],["newer",code,type,version+1],
      ["wrong-vendor",code+1,type,version-1],["wrong-image",code,type+1,version-1],
      ["wrong-model",code,type,version-1,undefined,{model:"TS0601-audit"}],
      ["wrong-manufacturer",code,type,version-1,undefined,{manufacturer:"_TZE200_audit"}],
    ] : [
      ["eligible",code,0x114,99,3],["wrong-vendor",0x100c,0x114,99,3],["wrong-image",code,0x115,99,3],
      ["hw-min",code,0x114,99,2],["hw-max",code,0x114,99,4],["hw-low",code,0x114,99,1],
      ["hw-high",code,0x114,99,5],["hw-unknown",code,0x114,99,undefined],
      ["installed",code,0x114,100,3],["newer",code,0x114,101,3],
    ];
    row.ota_validation={identity_source:"synthetic",manufacturer_code:code,profile_allows_ota:native.allows_ota,matched:0,total:variants.length};
    const result=row.ota_validation;
    if (isTuya) {
      result.identity_source=publicIdentity ? "public_manifest" : "not_established";
      result.evidence_url=tuyaIndexSource;
      result.physical_installation="not_tested";
      if (!publicIdentity) result.reason="No exact fingerprint in the OTA evidence fixture";
      else Object.assign(result,{image_type:type,version});
    }
    if (mapped.ota!==true) {result.reason="Custom upstream OTA metadata";continue;}
    active.push([row,variants,!isTuya || publicIdentity]);
    const endpoint=240;
    const topology=[...native.endpoints,{id:endpoint,in_clusters:[0x19],out_clusters:[0x19]}];
    result.route_verified=native.ota_route?.client_endpoint===endpoint &&
      native.ota_route?.missing_client_rejected===true && native.ota_route?.server_only_rejected===true;
    result.protocol_verified=protocolByVendor[row.vendor]===true;
    for (const [name,manufacturer,image_type,version,hardware,identity] of variants) {
      const profile=identity ? {...native,...identity} : native;
      const device=createDevice(profile,topology,{
        supportsOutputCluster(cluster){return cluster==="genOta" && this.outputClusters.includes(0x19);},
      });
      device.findMatchingOtaImage=Device.prototype.findMatchingOtaImage;
      inputs.push({model:profile.model,manufacturer:profile.manufacturer,query:{current:{manufacturer,image_type,version},hardware}});
      const result=await Device.prototype.checkOta.call(device,{url:file},
        {manufacturerCode:manufacturer,imageType:image_type,fileVersion:version,hardwareVersion:hardware},{});
      if (isTuya) assert.equal(result.available,publicIdentity && name==="older",
        `Unexpected upstream OTA selection for ${row.manufacturer} (${name})`);
      const image=result.availableMeta;
      expected.push(result.available?{manufacturer:image.manufacturerCode,image_type:image.imageType,version:image.fileVersion}:null);
    }
  }
  writeFileSync(join(work,"ota-queries.json"),JSON.stringify(inputs));
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","ota::tests::parity_image_selection",
    "--","--exact","--ignored"],{env:{...process.env,ZHUB_DIFFERENTIAL_DIR:work},stdio:"inherit"});
  const actual=JSON.parse(readFileSync(join(work,"ota-selected.json")));
  assert.equal(actual.length,expected.length);
  let i=0;
  for (const [row,variants,positiveIdentity] of active) {
    const result=row.ota_validation;
    for (const [name] of variants) {
      const reference=expected[i], local=result.profile_allows_ota ? actual[i] : null;
      try {assert.deepEqual(local,reference);result.matched++;}
      catch { (result.differences??=[]).push({name,reference,local}); }
      i++;
    }
    result.simulation_verified=positiveIdentity && result.profile_allows_ota===true && result.route_verified===true &&
      result.protocol_verified===true && result.matched===result.total;
    result.physical_installation="not_tested";
  }
}
