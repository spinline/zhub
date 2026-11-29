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
  const endpoint={async commandResponse(commandCluster, command,payload){reply=frame(command,payload);}};
  const session=new OtaSession("test",endpoint,image,()=>{}, {baseSize:50,responseDelay:0,requestTimeout:150000},()=>{});
  for (const {offset,limit,max,request,response,next} of native.blocks) {
    const pageSize=limit<50?limit:0;
    compare(`${pageSize?"Image Page Request":"Image Block Request"} offset ${offset}`,
      frame(pageSize?"imagePageRequest":"imageBlockRequest",{fieldControl:0,...ids,
        fileOffset:offset,maximumDataSize:max,pageSize,responseSpacing:100},Zcl.Direction.CLIENT_TO_SERVER),request);
    const count=await session.sendImageBlockResponse({...ids,fileOffset:offset,maximumDataSize:max},3,0,pageSize,false);
    compare(`${pageSize?"Image Page":"Image Block"} offset ${offset}`,reply,response);
    compare(`Next offset ${offset}`,offset+count,next);
  }
  compare("Upgrade End Response",frame("upgradeEndResponse",{...ids,currentTime:0,upgradeTime:1}),native.end);
  const report={reference:"zigbee-herdsman",version:require("zigbee-herdsman/package.json").version,results};
  writeFileSync(output,JSON.stringify(report,null,2)+"\n");
  console.log(`${results.filter(x=>x.passed).length}/${results.length} OTA comparisons match`);
  if(results.some(x=>!x.passed))process.exitCode=1;
} finally {
  rmSync(temp,{recursive:true,force:true});
}
