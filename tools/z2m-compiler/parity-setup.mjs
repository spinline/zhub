import assert from "node:assert/strict";
import { isDeepStrictEqual } from "node:util";
import { createDevice } from "./reference-context.mjs";

export function tuyaNumericBinaryContracts(mapped, native, tuya) {
  // Match the actual datapoint converter and equality predicate. The
  // signedness of a 32-bit value cannot change equality to zero or one.
  const datapoints=mapped.meta?.tuyaDatapoints;
  if (!Array.isArray(datapoints)) return [];
  const index=mapped.fromZigbee.indexOf(tuya.fz.datapoints);
  if (index<0) return [];
  return native.features.flatMap(({key,source})=>{
    if (source.kind!=="tuya" || source.dp_type!==2 || ![0,1].includes(source.binary_on)) return [];
    const entries=datapoints.filter(entry=>entry[0]===source.dp || entry[1]===key);
    const expected=source.binary_on===0 ? tuya.valueConverter.trueFalse0 : tuya.valueConverter.trueFalse1;
    if (entries.length!==1 || entries[0].length!==3 || entries[0][0]!==source.dp ||
        entries[0][1]!==key || entries[0][2]!==expected ||
        expected?.from?.toString()!=="(v) => v === valueTrue.valueOf()") return [];
    return [{key,dp:source.dp,endpoint:source.endpoint,on:source.binary_on,converter:index}];
  });
}

export async function tuyaRegistryContract(reference, device, mapped, native, tuya) {
  if (!mapped.onEvent || typeof native.tuya_query_on_announce!=="boolean" ||
      !native.features.length || native.features.some(feature=>feature.source.kind!=="tuya") ||
      mapped.fromZigbee.some(converter=>converter.cluster!=="manuSpecificTuya")) return;
  const raw=await reference.findDefinition(device);
  const announce=native.tuya_query_on_announce;
  const options=announce ? {dp:true,queryOnDeviceAnnounce:true} : {dp:true};
  const known=tuya.modernExtend.tuyaBase(options).onEvent;
  const handlers=[raw?.onEvent,...(raw?.extend ?? []).flatMap(extend=>extend.onEvent ?? [])].filter(Boolean);
  if (handlers.length!==known.length || handlers.some((handler,index)=>handler.toString()!==known[index].toString())) return;
  const clusters=[], expected=[];
  const deviceFor=registrations=>({...device,addCustomCluster(name,definition){registrations.push({name,definition});}});
  const data=dev=>({device:dev,state:{},options:{},from:{},to:{},deviceExposesChanged(){
    throw new Error("Unexpected Tuya onEvent expose change");
  }});
  const probe=deviceFor(clusters);
  try {
    for (const handler of known) await handler({type:"start",data:data(deviceFor(expected))});
    await mapped.onEvent({type:"start",data:data(probe)});
    if (!isDeepStrictEqual(clusters,expected)) return;
    // These registrations contain no wire actions. The profile exclusively
    // consumes the main Tuya DP cluster, which these extensions never replace.
    if (clusters.some(({definition})=>definition.ID===0xef00)) return;
    const events=["deviceJoined","deviceNetworkAddressChanged","deviceOptionsChanged","deviceInterview","stop"];
    if (!announce) events.push("deviceAnnounce");
    for (const type of events)
      await mapped.onEvent({type,data:data(probe)});
    if (!isDeepStrictEqual(clusters,expected)) return;
    return {verified:!announce,scope:announce ? "tuya_dp_announce_query" : "tuya_dp_registry_only",
      clusters:clusters.map(({name,definition})=>[name,definition.ID])};
  } catch { return undefined; }
}

export async function ikeaLifecycleContract(reference, device, mapped, ikea, Zcl) {
  if (mapped.vendor!=="IKEA" || !mapped.onEvent) return;
  const raw=await reference.findDefinition(device);
  const bulb=ikea.ikeaLight().onEvent[0];
  const register=ikea.addCustomClusterManuSpecificIkeaUnknown().onEvent[0];
  const handlers=[raw?.onEvent,...(raw?.extend ?? []).flatMap(e=>e.onEvent ?? [])].filter(Boolean);
  const startup=handlers.filter(handler=>handler!==bulb);
  const announce=handlers.filter(handler=>handler===bulb);
  if (!handlers.length || announce.length>1 || startup.length>1 ||
      startup.some(handler=>handler.toString()!==register.toString())) return;
  const clusters=[];
  const probe={...device,addCustomCluster(name,cluster){clusters.push({name,cluster});}};
  await mapped.onEvent({type:"start",data:{device:probe,state:{},options:{}}});
  // A registration without attributes or commands adds no wire behavior.
  const verified=clusters.length===startup.length && clusters.every(({name,cluster})=>
    name==="manuSpecificIkeaUnknown" && cluster.ID===0xfc7c &&
    cluster.manufacturerCode===Zcl.ManufacturerCode.IKEA_OF_SWEDEN &&
    [cluster.attributes,cluster.commands,cluster.commandsResponse].every(entries=>entries && !Object.keys(entries).length));
  if (verified) return announce.length ? "announce" : "empty_cluster_registration";
}

export async function captureConfigure(mapped, fixture, topology, Zcl, addCustomCluster, readManufacturerCode, populated = false, profileFields = []) {
  const operations = [], unknownReads = [];
  const customClusters = {};
  const cluster = (key, manufacturer) => Zcl.Utils.getCluster(key, manufacturer, customClusters);
  const attr = (definition, key) => {
    if (typeof key === "object") return {id:key.ID ?? key.id, type:key.type};
    const matching = typeof key === "number" || /^\d+$/.test(key)
      ? Object.values(definition.attributes).find(attribute=>attribute.ID === Number(key))
      : definition.attributes[key];
    return {id:matching?.ID ?? Number(key), type:matching?.type};
  };
  const capture = (ep, name, key, attributes, options = {}) => {
    const definition = cluster(key, options.manufacturerCode);
    const manufacturer = options.manufacturerCode ?? null;
    for (const key of attributes) {
      const {id} = attr(definition,key);
      if (!Number.isInteger(id)) throw new Error(`Unknown attribute ${key} on cluster ${definition.ID}`);
      operations.push({kind:name,endpoint:ep,cluster:definition.ID,manufacturer,attribute:id});
    }
  };
  const resolveBinding = (ep, name, key, target) => {
    operations.push({kind:name,endpoint:ep,cluster:cluster(key).ID,target_endpoint:target.ID ?? null});
  };
  // Exercise both absent and plausible present values for the attributes with
  // defined synthetic scenarios. Every other hardware-dependent read stays open.
  const samples = {
    0x0000: {0:3,1:0x65,4:fixture.manufacturer ?? "Synthetic",5:fixture.model,7:1,0xfffe:0},
    0x0001: {0x0020:30,0x0021:180},
    0x0006: {0:1,0x4003:0xff},
    0x0008: {0:125},
    0x0300: {3:29800,4:24400,7:250,0x400a:0x1f,0x400b:153,0x400c:500},
    0x0400: {0:10000},
    0x0402: {0:2150},
    0x0403: {0:1013},
    0x0405: {0:5000},
    0x0406: {0:1},
    0x0408: {0:3200},
    0x040d: {0:0.0004},
    0x0702: {0:1000},
    0x0b04: {0x0505:230,0x0508:2,0x050b:400},
  };
  function catalogSample(endpoint, clusterId, id, manufacturer) {
    const field = profileFields.find(field=>field.zcl?.cluster === clusterId && field.zcl.attribute === id &&
      (field.zcl.manufacturer ?? null) === (manufacturer ?? null) &&
      (field.zcl.endpoint == null || field.zcl.endpoint === endpoint));
    if (!field) return undefined;
    const kind = field.kind;
    if (kind?.type === "enum") return kind.options?.[0]?.raw;
    if (kind?.type === "number" && Number.isFinite(kind.min)) return Math.trunc(kind.min*(kind.divisor ?? 1));
  }
  const stored = new Map();
  const hooks = {
    supportsInputCluster(key) {return this.inputClusters.includes(cluster(key).ID);},
    supportsOutputCluster(key) {return this.outputClusters.includes(cluster(key).ID);},
    getInputClusters() {return this.inputClusters.map(key=>cluster(key));},
    getOutputClusters() {return this.outputClusters.map(key=>cluster(key));},
    getClusterAttributeValue(key, name) {
      return stored.get(JSON.stringify([this.ID,cluster(key).ID,name]));
    },
    saveClusterAttributeKeyValue(key, attributes) {
      for (const [name, value] of Object.entries(attributes)) stored.set(JSON.stringify([this.ID,cluster(key).ID,name]),value);
    },
    save() {},
    async bind(key, target) {resolveBinding(this.ID,"bind",key,target);},
    async unbind(key, target) {resolveBinding(this.ID,"unbind",key,target);},
    async configureReporting(key, fields, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      const manufacturerCode = readManufacturerCode(definition,fields,options);
      for (const field of fields) {
        const {id,type} = attr(definition,field.attribute);
        if (!Number.isInteger(id) || !Number.isInteger(type)) throw new Error("Unknown reporting attribute/type");
        // Compare the actual wire integer/float after Herdsman serialization.
        // The converter can pass fractional thresholds for integer ZCL attributes.
        const payload = [{direction:0,attrId:id,dataType:type,minRepIntval:field.minimumReportInterval,
          maxRepIntval:field.maximumReportInterval,repChange:field.reportableChange}];
        const frame = Zcl.Frame.create(Zcl.FrameType.GLOBAL,Zcl.Direction.CLIENT_TO_SERVER,false,
          manufacturerCode,0,"configReport",definition,payload,customClusters);
        const wire = frame.toBuffer();
        const [encoded] = Zcl.Frame.fromBuffer(definition.ID,Zcl.Header.fromBuffer(wire),wire,customClusters).payload;
        operations.push({kind:"report",endpoint:this.ID,cluster:definition.ID,manufacturer:manufacturerCode ?? null,
          attribute:id,data_type:type,min:encoded.minRepIntval,max:encoded.maxRepIntval,
          change:encoded.repChange ?? null});
      }
    },
    async read(key, attributes, options) {
      const definition = cluster(key, options?.manufacturerCode);
      const manufacturerCode = readManufacturerCode(definition,attributes,options);
      capture(this.ID,"read",key,attributes,{...options,manufacturerCode});
      const result = {};
      for (const name of attributes) {
        const id = attr(definition,name).id;
        const descriptor = Object.values(definition.attributes).find(attribute=>attribute.ID === id);
        if (/(multiplier|divisor)$/i.test(descriptor?.name ?? "")) result[name] = 10;
        else {
          const value = samples[definition.ID]?.[id] ?? catalogSample(this.ID,definition.ID,id,manufacturerCode);
          if (value === undefined) unknownReads.push({endpoint:this.ID,cluster:definition.ID,attribute:id});
          else if (populated) result[name] = value;
        }
      }
      this.saveClusterAttributeKeyValue(key,result);
      return result;
    },
    async write(key, attributes, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      for (const [name, value] of Object.entries(attributes)) {
        const descriptor = attr(definition,name);
        operations.push({kind:"write",endpoint:this.ID,cluster:definition.ID,
          manufacturer:options.manufacturerCode ?? null,attribute:descriptor.id,data_type:value?.type ?? descriptor.type,
          value:value?.value ?? value});
      }
    },
    async command(key, name, payload, options = {}) {
      const definition = cluster(key, options.manufacturerCode);
      operations.push({kind:"command",endpoint:this.ID,cluster:definition.ID,
        manufacturer:options.manufacturerCode ?? null,command:Zcl.Utils.getClusterCommand(definition,name).ID,payload});
    },
  };
  const device = createDevice(fixture, topology, hooks, customClusters);
  // Real herdsman merges custom definitions into standard clusters.
  device.addCustomCluster = addCustomCluster;
  // Zhub's coordinator application endpoint, also used by the Rust binding plan.
  const coordinator = {ID:1,deviceIeeeAddress:"0x00124b0000000002"};
  let error;
  if (mapped.configure) {
    let timer;
    try {
      await Promise.race([
        mapped.configure(device,coordinator,mapped),
        new Promise((_,reject)=>{timer=setTimeout(()=>reject(new Error("Mock configure deadline")), 750);}),
      ]);
    } catch (failure) {error = failure.message;}
    finally {clearTimeout(timer);}
  }
  return {operations,unknownReads,error,customClusters,meterAttributes:Object.fromEntries(
    [...stored].filter(([key])=>/(Multiplier|Divisor)"\]$/i.test(key)),
  )};
}

function orderMatters(first, next) {
  if (first.endpoint !== next.endpoint || first.cluster !== next.cluster) return false;
  if ([first.kind,next.kind].every(kind=>["bind","unbind","report"].includes(kind)))
    return first.kind !== "report" || next.kind !== "report" || first.attribute === next.attribute;
  if (first.kind === "command" || next.kind === "command") return true;
  return (first.kind === "write" || next.kind === "write") && first.attribute === next.attribute &&
    first.manufacturer === next.manufacturer;
}

export function compareSetup(expected, native, Zcl) {
  const normalized = native.map(operation => {
    if (operation.kind === "factor_read") return {...operation,kind:"read"};
    if (operation.kind === "report" && !Zcl.Utils.isAnalogDataType(operation.data_type)) return {...operation,change:null};
    return operation;
  });
  const remaining = new Set(normalized.keys()), missing = [], matched = [], orderDifferences = [];
  const bindings = new Set(), redundantBindings = [];
  for (const operation of expected.operations) {
    const binding = JSON.stringify([operation.endpoint,operation.cluster,operation.target_endpoint]);
    if (operation.kind === "unbind") bindings.delete(binding);
    if (operation.kind === "bind" && bindings.has(binding)) {
      // Identical ZDO bind requests are idempotent with a successful first bind.
      // Keep their evidence and compare the first occurrence's order.
      redundantBindings.push(operation);
      continue;
    }
    if (operation.kind === "bind") bindings.add(binding);
    const index = [...remaining].find(index=>isDeepStrictEqual(normalized[index],operation));
    if (index === undefined) missing.push(operation);
    else {
      for (const [previousIndex, previous] of matched)
        if (previousIndex > index && orderMatters(previous,operation)) orderDifferences.push({first:previous,then:operation});
      matched.push([index,operation]);
      remaining.delete(index);
    }
  }
  const additional = [...remaining].map(index=>normalized[index]);
  const changes = additional.filter(operation=>operation.kind !== "read");
  const status = expected.error ? "incomplete" : missing.length || changes.length || orderDifferences.length ? "different" :
    expected.unknownReads.length ? "incomplete" : expected.operations.length || changes.length ? "sampled_match" : "not_applicable";
  const classified = changes.map(operation=>({
    operation,
    category:operation.kind === "ias_enroll" ? "controller_interview_scope" :
      operation.kind === "command" && operation.cluster === 0xef00 && operation.command === 3 ? "zhub_initial_state_query" : "unclassified",
  }));
  return {status,matched:matched.map(([,operation])=>operation),missing,additional,order_differences:orderDifferences,
    redundant_reference_bindings:redundantBindings,classified_additional:classified,
    upstream_operations:expected.operations,native_operations:native,unknown_reads:expected.unknownReads,error:expected.error ?? null};
}

export function tuyaSnapshotEndpoint(setup) {
  if (setup?.status!=="different" || setup.error || setup.unknown_reads?.length!==0 ||
      setup.missing?.length!==0 || setup.order_differences?.length!==0 || setup.classified_additional?.length!==1) return;
  const [{operation,category}]=setup.classified_additional;
  if (category!=="zhub_initial_state_query" || operation.kind!=="command" ||
      operation.cluster!==0xef00 || operation.command!==3 || operation.manufacturer!==null ||
      Object.keys(operation.payload).length || !Number.isInteger(operation.endpoint)) return;
  if (setup.populated && tuyaSnapshotEndpoint(setup.populated)!==operation.endpoint) return;
  return operation.endpoint;
}

// Device configure callbacks omit enrollment. Capture the reference
// controller's interview on an isolated synthetic IAS endpoint.
export async function captureLegacyIasInterview(Device, endpointId) {
  const coordinator = {ieeeAddr:"0x0102030405060708",endpoints:[{ID:1}]};
  const capture = async (scenario, reads) => {
    const operations=[];
    const endpoint={
      ID:endpointId,
      async updateSimpleDescriptor() {},
      supportsInputCluster:cluster=>cluster==="ssIasZone",
      async read(cluster,attributes) {
        operations.push({kind:"read",cluster,attributes});
        if (!reads.length) throw new Error("Unexpected IAS read");
        return reads.shift();
      },
      async write(cluster,attributes) { operations.push({kind:"write",cluster,attributes}); },
      async command(cluster,command,payload) { operations.push({kind:"command",cluster,command,payload}); },
    };
    const device={_manufacturerID:1,manufacturerID:1,_type:"EndDevice",
      ieeeAddr:"0x00124b0000000001",endpoints:[endpoint],_endpoints:[endpoint],
      async updateActiveEndpoints() {}};
    await Device.prototype.interviewInternal.call(device,false);
    assert.equal(reads.length,0,"Reference skipped an IAS readback");
    return {scenario,operations};
  };
  const byType=Device.byType;
  Device.byType=type=>type==="Coordinator" ? [coordinator] : [];
  try {
    const enrolled={zoneState:1,iasCieAddr:coordinator.ieeeAddr};
    const pending={zoneState:0,iasCieAddr:coordinator.ieeeAddr};
    return [
      await capture("already_enrolled",[enrolled]),
      await capture("initial_enrollment",[{zoneState:0},enrolled]),
      await capture("wrong_coordinator",[{zoneState:1,iasCieAddr:"0x0000000000000000"},enrolled]),
      await capture("delayed_confirmation",[{zoneState:0},pending,enrolled]),
    ];
  } finally {
    Device.byType=byType;
  }
}
