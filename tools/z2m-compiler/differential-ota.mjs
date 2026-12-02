// Compare the native OTA server with the same zigbee-herdsman used for the
// regular Zigbee2MQTT differential tests. No radio or network is used.
import {execFileSync} from "node:child_process";
import {createRequire} from "node:module";
import {mkdtempSync, readFileSync, rmSync, writeFileSync} from "node:fs";
import {join, resolve} from "node:path";
import {tmpdir} from "node:os";
import assert from "node:assert/strict";

const [checkout, output] = process.argv.slice(2);
if (!checkout || !output) throw new Error("Usage: differential-ota.mjs <upstream checkout> <report>");
const upstream = resolve(checkout);
const require = createRequire(join(upstream,"package.json"));
const {Zcl} = require("zigbee-herdsman");
const {parseOtaImage, OtaSession} = require(join(upstream,"node_modules/zigbee-herdsman/dist/controller/helpers/ota.js"));
const temp = mkdtempSync(join(tmpdir(),"zhub-ota-diff-"));
const results = [];
function compare(name, expected, actual) {
  let passed=true;
  try { assert.deepEqual(actual,expected); }
  catch { passed=false; }
  results.push({name,passed,expected,actual});
}
function frame(command,payload,direction=Zcl.Direction.SERVER_TO_CLIENT) {
  const packet=Zcl.Frame.create(Zcl.FrameType.SPECIFIC,direction,true,undefined,3,command,"genOta",payload,{});
  return [...packet.toBuffer().subarray(packet.header.length)];
}
try {
  execFileSync("cargo",["+nightly-2026-10-16","test","--locked","--bin","zhub","ota::tests::differential_ota_fixtures","--","--exact","--ignored"],
    {env:{...process.env,ZHUB_OTA_FIXTURE:temp},stdio:"inherit"});
  const native=JSON.parse(readFileSync(join(temp,"results.json")));
  const image=parseOtaImage(readFileSync(join(temp,"image.ota")));
  const {manufacturerCode,imageType,fileVersion,totalImageSize}=image.header;
  const ids={manufacturerCode,imageType,fileVersion};
  compare("Image Notify",frame("imageNotify",{payloadType:0,queryJitter:100}),native.notify);
  const query=native.identity;
  compare("Query Next Image with explicit hardware",
    frame("queryNextImageRequest",{fieldControl:1,manufacturerCode,imageType,fileVersion:query.current.version,hardwareVersion:query.hardware},
      Zcl.Direction.CLIENT_TO_SERVER),native.query);
  compare("Query Next Image Response",frame("queryNextImageResponse",{status:0,...ids,imageSize:totalImageSize}),native.offer);
  let reply;
  let loseAcknowledgement = false;
  const endpoint = {async commandResponse(cluster, command, payload) {
    assert.equal(cluster, "genOta");
    if (loseAcknowledgement) throw new Error("simulated APS acknowledgement loss");
    reply = frame(command, payload);
  }};
  const session=new OtaSession("test",endpoint,image,()=>{}, {baseSize:50,responseDelay:0,requestTimeout:150000},()=>{});
  for (const [index, block] of native.blocks.entries()) {
    const {offset,pageOffset,pageSize,max,request,response,next} = block;
    const label = `case ${index + 1}, offset ${offset}, page offset ${pageOffset}`;
    compare(`${pageSize?"Image Page Request":"Image Block Request"} ${label}`,
      frame(pageSize?"imagePageRequest":"imageBlockRequest",{fieldControl:0,...ids,
        fileOffset:offset,maximumDataSize:max,pageSize,responseSpacing:100},Zcl.Direction.CLIENT_TO_SERVER),request);
    const count=await session.sendImageBlockResponse({...ids,fileOffset:offset,maximumDataSize:max},3,pageOffset,pageSize,false);
    compare(`${pageSize?"Image Page":"Image Block"} ${label}`,reply,response);
    compare(`Next offset ${label}`,offset+count,next);
  }
  const firstBlock = {...ids,fileOffset:0,maximumDataSize:50};
  loseAcknowledgement = true;
  const afterLoss = await session.sendImageBlockResponse(firstBlock,3,0,0,false);
  compare("APS acknowledgement loss keeps the same offset",afterLoss,native.afterLostAck);
  loseAcknowledgement = false;
  const afterRetry = await session.sendImageBlockResponse(firstBlock,3,0,0,false);
  compare("Retried block advances after acknowledgement",afterRetry,native.afterRetriedAck);
  await assert.rejects(session.sendImageBlockResponse(firstBlock,3,0,0,true),/^Error: abort$/);
  compare("Cancellation status frame",reply,native.abort);
  for (const {label,filename,response,next,requestTimeout} of native.vendors) {
    const vendorImage = parseOtaImage(readFileSync(join(temp,filename)));
    const {manufacturerCode,imageType,fileVersion} = vendorImage.header;
    const settings = {baseSize:50,responseDelay:0,requestTimeout:600000};
    const vendorSession = new OtaSession(label,endpoint,vendorImage,()=>{},settings,()=>{});
    compare(`${label} idle timeout`,settings.requestTimeout,requestTimeout);
    const offset = await vendorSession.sendImageBlockResponse(
      {manufacturerCode,imageType,fileVersion,fileOffset:0,maximumDataSize:64},3,0,0,false);
    compare(`${label} block size and payload`,{offset,frame:reply},{offset:next,frame:response});
  }
  compare("Upgrade End Response",frame("upgradeEndResponse",{...ids,currentTime:0,upgradeTime:1}),native.end);
  const report={scope:"shared_protocol_simulation",physical_hardware:false,reference:"zigbee-herdsman",version:require("zigbee-herdsman/package.json").version,results};
  writeFileSync(output,JSON.stringify(report,null,2)+"\n");
  console.log(`${results.filter(x=>x.passed).length}/${results.length} OTA comparisons match`);
  if(results.some(x=>!x.passed))process.exitCode=1;
} finally {
  rmSync(temp,{recursive:true,force:true});
}
